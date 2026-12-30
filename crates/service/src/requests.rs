//! What each tray request does.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use core_protocol::message::{
    self as proto, Filter, MAX_NAME, MAX_PATH, MAX_SOURCES, ResultRow, Results, RowOpen,
    ServiceReply, SourceKind, SourceState, SourceStatus, Status, Timestamp,
};
use index_store::{SortKey, VolumeId, VolumeState};
use query_engine::{Clock, Options};

use crate::drives::{NOT_CONNECTED, UNKNOWN};
use crate::text_search::{Asked, Terms};
use crate::{Shared, drives, now, peers, plugins};

/// A search read and ready to run, kept for "more rows".
pub(crate) struct Prepared {
    pub id: proto::RequestId,
    query: query_engine::Query,
    sort: SortKey,
    descending: bool,
    /// The volumes left out as offline, fixed when the search arrives so its
    /// "more rows" match its first rows.
    left_out: Vec<VolumeId>,
    /// The files found by their text, once they are looked up.
    pub text: Option<crate::text_search::Found>,
}

fn sort_key(k: proto::SortKey) -> SortKey {
    match k {
        // Relevance has no meaning for names; name order stands in.
        proto::SortKey::Relevance | proto::SortKey::Name => SortKey::Name,
        proto::SortKey::Folder => SortKey::Path,
        proto::SortKey::Size => SortKey::Size,
        proto::SortKey::Modified => SortKey::Modified,
        proto::SortKey::Created => SortKey::Created,
        proto::SortKey::Extension => SortKey::Extension,
        proto::SortKey::Attributes => SortKey::Attributes,
    }
}

impl Prepared {
    /// The pieces of text the search looks for in a file's text; nothing
    /// when it looks for none.
    pub fn terms(&self) -> Option<Terms> {
        self.query.text_terms().map(Terms::of)
    }

    /// What has to be looked up in the text of files; nothing when the
    /// search asks nothing of it.
    pub fn asked(&self) -> Option<Asked> {
        let sets = self.query.in_text().to_vec();
        let terms = self.terms();
        if terms.is_none() && sets.is_empty() {
            return None;
        }
        Some(Asked {
            also: terms.filter(|_| !self.query.is_text_only()),
            sets,
            pieces: self.terms().unwrap_or_else(|| Terms::of(&[])),
        })
    }
}

/// Reads the search term and adds the tray's filters to it. It finds files
/// by name until [`Prepared::text`] is filled in.
pub(crate) fn prepare(
    shared: &Shared,
    q: &proto::Query,
) -> Result<Prepared, query_engine::ParseError> {
    // The time zone rules, read once for every date in this search term.
    let zone = localtime::Zone::now();
    let offset_at = |utc| zone.offset_at(utc);
    let clock = Clock {
        now: now(),
        offset_at: &offset_at,
    };
    let shortcuts: Vec<(&str, &str)> = q
        .shortcuts
        .iter()
        .map(|s| (s.name.as_str(), s.text.as_str()))
        .collect();
    let mut query = query_engine::parse_with_shortcuts(&q.text, &shortcuts, &clock)?;
    let mut extensions = Vec::new();
    let (mut lo, mut hi) = (None::<u64>, None::<u64>);
    let (mut from, mut until) = (None::<i64>, None::<i64>);
    let mut sources = Vec::new();
    for f in &q.filters {
        match f {
            Filter::Extension(e) => extensions.push(e.as_str()),
            Filter::SizeAtLeast(n) => lo = Some(lo.map_or(*n, |l| l.max(*n))),
            Filter::SizeAtMost(n) => hi = Some(hi.map_or(*n, |h| h.min(*n))),
            Filter::ModifiedFrom(t) => from = Some(from.map_or(t.0, |f| f.max(t.0))),
            // "Until" includes the second given.
            Filter::ModifiedUntil(t) => {
                let end = t.0.saturating_add(1);
                until = Some(until.map_or(end, |u| u.min(end)));
            }
            Filter::NoHidden => query.require_visible(),
            Filter::Source(s) => sources.push(*s),
            // No local file has a category.
            Filter::Category(_) => query.require_nothing(),
        }
    }
    if !extensions.is_empty() {
        query.require_extensions(&extensions);
    }
    if lo.is_some() || hi.is_some() {
        query.require_size(lo.unwrap_or(0), hi.unwrap_or(u64::MAX));
    }
    if from.is_some() || until.is_some() {
        query.require_modified(from.unwrap_or(i64::MIN), until.unwrap_or(i64::MAX));
    }
    // Everything in the index counts as local: a filter for other sources
    // alone finds nothing.
    if !sources.is_empty() && !sources.contains(&SourceKind::Local) {
        query.require_nothing();
    }
    Ok(Prepared {
        text: None,
        id: q.id,
        query,
        sort: sort_key(q.sort.key),
        descending: q.sort.descending,
        left_out: if q.include_offline {
            Vec::new()
        } else {
            offline(shared)
        },
    })
}

/// The volumes whose drive is not there now.
fn offline(shared: &Shared) -> Vec<VolumeId> {
    let index = &shared.index;
    let all = index.volumes().into_iter().map(|v| v.id);
    all.filter(|v| matches!(index.state(*v), Some(VolumeState::Offline { .. })))
        .collect()
}

/// Every volume but these. Left out before sorting and counting, so the
/// total and the rows match. One still out of sight is named too: a search
/// finds what takes the place of another, also in that moment.
fn all_but(shared: &Shared, left_out: &[VolumeId]) -> Option<Vec<VolumeId>> {
    if left_out.is_empty() {
        return None;
    }
    let all = shared.index.volumes().into_iter().map(|v| v.id);
    Some(all.filter(|v| !left_out.contains(v)).collect())
}

/// The volumes a search may look in when offline ones are left out.
pub(crate) fn online(shared: &Shared) -> Option<Vec<VolumeId>> {
    all_but(shared, &offline(shared))
}

/// Room the rows of one answer may take, about half the largest frame
/// (core-protocol `MAX_FRAME_LEN`, 16 MB).
const MAX_ANSWER_BYTES: usize = 8 << 20;
/// A row's packed size besides its name and folder, at most (sizes, dates
/// and flags; generous).
const ROW_OVERHEAD: usize = 64;

/// A row's full path, as the store of what was read from files keeps it.
pub(crate) fn path_of(folder: &str, name: &str) -> String {
    if folder.ends_with(std::path::is_separator) {
        format!("{folder}{name}")
    } else {
        format!("{folder}{}{name}", std::path::MAIN_SEPARATOR)
    }
}

/// A search ends with an error after this long.
const SEARCH_LIMIT: Duration = Duration::from_secs(30);

/// How long a search is made again while changes are being placed in the
/// sorted lists. The placing takes well under a second.
const SETTLE_LIMIT: Duration = Duration::from_secs(5);

/// Ends a search early: when told to, or when it takes too long.
pub(crate) struct Stop {
    told: AtomicBool,
    until: Instant,
}

impl Stop {
    pub fn new() -> Self {
        Self::after(SEARCH_LIMIT)
    }

    fn after(limit: Duration) -> Self {
        Self {
            told: AtomicBool::new(false),
            until: Instant::now() + limit,
        }
    }

    pub fn tell(&self) {
        self.told.store(true, Ordering::Relaxed);
    }

    /// Told to end, whatever time it has left.
    pub fn is_told(&self) -> bool {
        self.told.load(Ordering::Relaxed)
    }

    pub fn is_due(&self) -> bool {
        self.told.load(Ordering::Relaxed) || Instant::now() >= self.until
    }
}

/// Why a search ended without an answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Ended {
    /// It was told to.
    Told,
    TooLong,
}

/// What the window shows for [`Ended::TooLong`].
pub(crate) fn too_long(query: proto::RequestId) -> ServiceReply {
    ServiceReply::QueryError {
        query,
        word: String::new(),
        message: format!(
            "The search was stopped because it took longer than {} seconds. \
             Make it more exact, or limit it to a folder.",
            SEARCH_LIMIT.as_secs()
        ),
    }
}

/// Searches until no batch of changes is being placed meanwhile, so every
/// row is in its place.
fn settled(
    index: &index_store::Index,
    p: &Prepared,
    options: &Options,
    stop: &Stop,
) -> Result<index_store::SearchResult, Ended> {
    let files = p.text.as_ref().map(|t| &t.files);
    let due = || stop.is_due();
    let settle_by = Instant::now() + SETTLE_LIMIT;
    loop {
        let found = query_engine::search_until(index, &p.query, options, files, Some(&due));
        if found.stopped {
            return Err(if stop.told.load(Ordering::Relaxed) {
                Ended::Told
            } else {
                Ended::TooLong
            });
        }
        if !found.settling || Instant::now() >= settle_by {
            return Ok(found);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Rows `rows` of a prepared search.
pub(crate) fn results(
    shared: &Shared,
    p: &Prepared,
    rows: proto::RowRange,
    stop: &Stop,
) -> Result<Results, Ended> {
    let options = Options {
        sort: p.sort,
        descending: p.descending,
        start: rows.start,
        end: rows.end,
        volumes: all_but(shared, &p.left_out),
    };
    let found = settled(&shared.index, p, &options, stop)?;
    // Each row's volume state, looked up once per volume.
    let mut offline: HashMap<VolumeId, bool> = HashMap::new();
    let mut bytes = 0usize;
    let rows = found
        .rows
        .into_iter()
        // Every row is sent, so each keeps its place in the window. A name
        // or folder longer than the protocol carries is cut and marked.
        .map(|r| {
            let offline = *offline.entry(r.volume).or_insert_with(|| {
                matches!(
                    shared.index.state(r.volume),
                    Some(VolumeState::Offline { .. })
                )
            });
            let line = p
                .text
                .as_ref()
                .filter(|_| !r.is_dir)
                .and_then(|t| t.line(&path_of(&r.folder, &r.name)));
            let (name, folder, cut) = cut_row(r.name, r.folder);
            ResultRow {
                line,
                name,
                folder,
                size: r.size,
                modified: Timestamp(r.modified),
                created: Timestamp(r.created),
                is_dir: r.is_dir,
                hidden: r.hidden,
                system: r.system,
                cut,
                offline,
                open: proto::RowOpen::Own,
            }
        })
        // An answer stays well under the largest frame. Rows are cut to
        // the limits above, so a full chunk of the search window always
        // fits (checked at build, next to `WINDOW_CHUNK`); only a far
        // larger request is ended early.
        .take_while(|r| {
            bytes += r.name.len() + r.folder.len() + ROW_OVERHEAD;
            bytes <= MAX_ANSWER_BYTES
        })
        .collect();
    Ok(Results {
        query: p.id,
        source: proto::Source::Local,
        total: found.total,
        first_row: options.start,
        lines: p.text.is_some(),
        text_comes: false,
        rows,
    })
}

/// Rows from a search plugin, as result rows under its name: the title as
/// the name, the detail as the folder.
pub(crate) fn plugin_results(
    query: proto::RequestId,
    name: String,
    rows: Vec<proto::PluginRow>,
    first: u32,
) -> Results {
    let rows: Vec<ResultRow> = rows
        .into_iter()
        .map(|r| ResultRow {
            name: r.title,
            folder: r.detail,
            size: 0,
            modified: Timestamp(0),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: r.open,
            line: None,
        })
        .collect();
    Results {
        query,
        source: proto::Source::Plugin { name },
        total: u64::from(first) + rows.len() as u64,
        first_row: first,
        lines: false,
        text_comes: false,
        rows,
    }
}

/// A paired machine's answer, as result rows under its name. The rows
/// passed the checks of a machine's answer on arrival: none opens
/// anything.
pub(crate) fn peer_results(query: proto::RequestId, mut a: net_peer::Answered) -> Results {
    if a.files {
        for r in a.rows.iter_mut().filter(|r| !r.is_dir && !r.cut) {
            r.open = RowOpen::Copy;
        }
    }
    Results {
        query,
        source: proto::Source::Peer { machine: a.machine },
        total: a.total,
        first_row: 0,
        lines: false,
        text_comes: false,
        rows: a.rows,
    }
}

/// Rows the search window asks for at a time (ui-tray `model::CHUNK`).
const WINDOW_CHUNK: usize = 200;
/// A chunk of rows at the longest name and folder fits in one answer:
/// 200 x (1,024 + 32,768 + 64) bytes = 6,771,200, under 8,388,608.
/// Checked when the service is built: it does not build otherwise.
const _: () = assert!(WINDOW_CHUNK * (MAX_NAME + MAX_PATH + ROW_OVERHEAD) <= MAX_ANSWER_BYTES);

/// A row's name and folder as sent: cut to what the protocol carries, and
/// whether anything was cut. An empty name, which no file system gives,
/// is sent as "?" and marked cut, so the row keeps its place.
fn cut_row(name: String, folder: String) -> (String, String, bool) {
    let cut = name.is_empty() || name.len() > MAX_NAME || folder.len() > MAX_PATH;
    let name = if name.is_empty() {
        "?".to_owned()
    } else {
        clip(name, MAX_NAME)
    };
    (name, clip(folder, MAX_PATH), cut)
}

fn clip(s: String, max: usize) -> String {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

pub(crate) fn status(shared: &Shared, id: proto::RequestId) -> Status {
    let index = &shared.index;
    // Owners' names and who is signed in, found before any lock is taken:
    // both can wait on the system.
    let owners: Vec<String> = shared
        .settings()
        .settings
        .sources
        .iter()
        .filter(|s| s.is_network())
        .map(|s| s.owner.clone())
        .collect();
    let names: HashMap<String, String> = owners
        .iter()
        .map(|o| (o.clone(), shared.owner_name(o)))
        .collect();
    let signed_in = if cfg!(windows) && !owners.is_empty() {
        fs_network::signed_in()
    } else {
        Vec::new()
    };
    // Read before the locks below: the machines have a lock of their own.
    let (peers_on, limits) = {
        let s = shared.settings();
        (s.settings.peers_on, peers::Limits::of(&s.settings))
    };
    let peers = shared.peers.status(peers_on, limits);
    let images = crate::images::status(shared);
    let mut plugins = shared.plugins.status();
    crate::images::activities(shared, &mut plugins, &images);
    let wants_sign_in = shared.net.wants_sign_in();
    let drives = shared.drives();
    let settings = shared.settings();
    let volumes: HashMap<u32, _> = index.volumes().into_iter().map(|v| (v.id.0, v)).collect();
    let list = settings
        .settings
        .sources
        .iter()
        .take(MAX_SOURCES)
        .map(|src| {
            let v = VolumeId(src.volume);
            let (kind, skipped, unwatched) = drives.details(v);
            let (entries, memory) = index.volume_stats(v).unwrap_or((0, 0));
            let state = match index.state(v) {
                Some(VolumeState::Online) => SourceState::Online,
                Some(VolumeState::Updating) => SourceState::Updating,
                Some(VolumeState::Offline { last_seen }) => SourceState::Offline {
                    last_seen: Timestamp(last_seen),
                },
                // Not in the index yet: about to be scanned if its drive is
                // there, else never seen since the index was lost.
                None if drives.present.contains_key(&v) => SourceState::Updating,
                None => SourceState::Offline {
                    last_seen: Timestamp(0),
                },
            };
            let (label, root) = match volumes.get(&src.volume) {
                Some(info) => (info.label.clone(), info.root.clone()),
                None => (src.place.clone(), src.place.clone()),
            };
            // The user knows the share, not where it is connected.
            let (label, root) = if src.share.is_empty() {
                (label, root)
            } else {
                (src.share.clone(), src.share.clone())
            };
            SourceStatus {
                volume: src.volume,
                label: clip(label, proto::MAX_LABEL),
                root: clip(root, MAX_PATH),
                kind: clip(kind, proto::MAX_LABEL),
                state,
                entries: entries as u64,
                memory_bytes: memory as u64,
                skipped,
                unwatched,
                forget_after_days: settings.settings.forget_after(Some(&src.drive)),
                folder: src.is_folder(),
                by_switch: src.by_switch,
                ignore_list: drives::ignore_list(src),
                found: drives.found(v),
                network: src.is_network(),
                owner: clip(
                    names.get(&src.owner).cloned().unwrap_or_default(),
                    proto::MAX_LABEL,
                ),
                rescan_minutes: src.rescan_minutes(),
                // Only Windows reads a share as its owner.
                waiting_for_owner: cfg!(windows)
                    && src.is_network()
                    && matches!(state, SourceState::Offline { .. })
                    && !fs_network::is_signed_in(&src.owner, &signed_in),
                sign_in_needed: matches!(state, SourceState::Offline { .. })
                    && wants_sign_in.contains(&v)
                    && (cfg!(windows) || !src.share.is_empty()),
                replaces: src.replaces.iter().take(MAX_SOURCES).copied().collect(),
                folders_top: clip(src.place.clone(), MAX_PATH),
                // Those not sent stay excluded (`KnownExcluded`).
                excluded: src
                    .excluded
                    .iter()
                    .filter(|f| !f.is_empty() && f.len() <= MAX_PATH)
                    .take(proto::MAX_EXCLUDED)
                    .cloned()
                    .collect(),
                without_plugins: src
                    .without_plugins
                    .iter()
                    .filter(|p| !p.is_empty() && p.len() <= proto::MAX_LABEL)
                    .take(proto::MAX_PLUGINS)
                    .cloned()
                    .collect(),
            }
        })
        .collect();
    let folder = |p: &std::path::Path| clip(p.display().to_string(), MAX_PATH);
    let index_bytes = crate::images::file_size(&shared.folders.index_file());
    let space = crate::space::of(&shared.folders, index_bytes, &images);
    Status {
        id,
        version: env!("CARGO_PKG_VERSION").to_owned(),
        index_folder: folder(&shared.folders.data),
        settings_folder: folder(&shared.folders.settings),
        administrator_rights: settings.settings.administrator_rights,
        logs_folder: shared
            .folders
            .logs
            .as_deref()
            .map(folder)
            .unwrap_or_default(),
        sources: list,
        fixed_drives: settings.settings.fixed_drives,
        add_new_fixed_drives: settings.settings.add_new_fixed_drives,
        first_start_answered: settings.settings.first_start_answered,
        plugins,
        peers,
        images,
        keeps_sign_in: shared.net.keeps(),
        index_bytes,
        space,
    }
}

fn refused(id: proto::RequestId, message: impl Into<String>) -> ServiceReply {
    ServiceReply::Refused {
        id,
        // It may name paths.
        message: clip(message.into(), proto::MAX_MESSAGE),
    }
}

fn done_or_refused<T>(id: proto::RequestId, r: Result<T, String>) -> ServiceReply {
    match r {
        Ok(_) => ServiceReply::Done { id },
        Err(message) => refused(id, message),
    }
}

/// Changes the settings and saves them; not saved, they stay as they were.
fn change_settings(
    shared: &Shared,
    id: proto::RequestId,
    change: impl FnOnce(&mut crate::Settings),
) -> ServiceReply {
    let mut s = shared.settings();
    if !s.is_writable() {
        return refused(id, s.not_writable());
    }
    match s.change(change) {
        Ok(()) => ServiceReply::Done { id },
        Err(e) => {
            shared.log.error(format!("settings not saved: {e}"));
            refused(
                id,
                format!(
                    "The setting could not be saved: {e}. Check the free space on its drive, then try again."
                ),
            )
        }
    }
}

/// By source, the excluded folders a window was sent or has sent itself. A
/// source may have more than a window is sent.
pub(crate) type KnownExcluded = HashMap<u32, Vec<String>>;

/// Requests other than searches.
pub(crate) fn command(
    shared: &Shared,
    req: &proto::TrayRequest,
    known: &mut KnownExcluded,
) -> Option<ServiceReply> {
    use proto::TrayRequest as R;
    let index = &shared.index;
    Some(match req {
        R::Status { id } => {
            let status = status(shared, *id);
            let sent = status.sources.iter();
            *known = sent.map(|s| (s.volume, s.excluded.clone())).collect();
            ServiceReply::Status(status)
        }
        R::Rescan { id, volume } => {
            if drives::rescan(shared, VolumeId(*volume)) {
                ServiceReply::Done { id: *id }
            } else {
                refused(*id, NOT_CONNECTED)
            }
        }
        R::Forget { id, volume } => {
            let v = VolumeId(*volume);
            let place = drives::path_of(shared, v);
            if index.state(v).is_none() {
                refused(*id, UNKNOWN)
            } else if drives::forget(shared, v) {
                shared.log.info(format!("{place}: forgotten on request"));
                ServiceReply::Done { id: *id }
            } else {
                refused(
                    *id,
                    "That drive is connected, so it stays in the index. To stop indexing it, \
                     remove it in Settings > Indexing.",
                )
            }
        }
        R::KeepDrive { id, volume } => {
            let v = VolumeId(*volume);
            // Held so the drive cannot arrive between the look and the
            // change, which would mark a present drive as unplugged.
            let _drives = shared.drives();
            match index.state(v) {
                Some(VolumeState::Offline { .. }) => {
                    index.set_state(v, VolumeState::Offline { last_seen: now() });
                    shared.changed();
                    ServiceReply::Done { id: *id }
                }
                Some(_) => ServiceReply::Done { id: *id },
                None => refused(*id, UNKNOWN),
            }
        }
        R::SetForgetAfter { id, volume, days } => {
            let v = VolumeId(*volume);
            if *days == Some(0) {
                return Some(refused(*id, "A drive is kept for at least one day."));
            }
            let key = crate::source_key(&shared.settings().settings, index, v);
            let Some(key) = key else {
                return Some(refused(*id, UNKNOWN));
            };
            change_settings(shared, *id, |s| s.set_forget_after(&key, *days))
        }
        R::SetExcluded {
            id,
            volume,
            folders,
        } => {
            let known = known.entry(*volume).or_default();
            let done = drives::set_excluded(shared, VolumeId(*volume), folders, known);
            if done.is_ok() {
                known.extend(folders.iter().cloned());
            }
            done_or_refused(*id, done)
        }
        R::SetWithoutPlugins {
            id,
            volume,
            plugins,
        } => done_or_refused(
            *id,
            plugins::set_without(shared, VolumeId(*volume), plugins),
        ),
        R::AddDrive { id, root } => done_or_refused(*id, drives::add_drive(shared, root)),
        R::AddFolder { id, path } => done_or_refused(*id, drives::add_folder(shared, path)),
        R::SetRescanMinutes {
            id,
            volume,
            minutes,
        } => done_or_refused(
            *id,
            drives::set_rescan_minutes(shared, VolumeId(*volume), *minutes),
        ),
        R::RemoveSource { id, volume } => {
            let v = VolumeId(*volume);
            let place = drives::path_of(shared, v);
            match drives::remove_source(shared, v) {
                Ok(()) => {
                    shared.log.info(format!("{place}: removed on request"));
                    ServiceReply::Done { id: *id }
                }
                Err(m) => refused(*id, m),
            }
        }
        R::SetIndexing {
            id,
            fixed_drives,
            add_new_fixed_drives,
        } => done_or_refused(
            *id,
            drives::set_indexing(shared, *fixed_drives, *add_new_fixed_drives),
        ),
        R::SetIgnoreList { id, volume, on } => {
            done_or_refused(*id, drives::set_ignore_list(shared, VolumeId(*volume), *on))
        }
        R::StopService { id } => match &shared.on_stop_request {
            Some(stop) => {
                shared.log.info("stop asked for by the window");
                stop();
                ServiceReply::Done { id: *id }
            }
            None => refused(
                *id,
                "The service is run by the system and cannot be stopped from the window.",
            ),
        },
        R::SetPluginOn { id, plugin, on } => {
            done_or_refused(*id, plugins::set_on(shared, plugin, *on))
        }
        R::SetPluginSetting {
            id,
            plugin,
            setting,
        } => done_or_refused(*id, plugins::set_setting(shared, plugin, setting)),
        R::SetPeersOn { id, on } => done_or_refused(*id, peers::set_on(shared, *on)),
        R::SetPeerLimits { id, machines, rows } => {
            let limits = peers::Limits {
                most: *machines,
                rows: *rows,
            };
            done_or_refused(*id, peers::set_limits(shared, limits))
        }
        R::Unpair { id, machine } => done_or_refused(*id, peers::unpair(shared, machine)),
        R::SetMachineOn { id, machine, on } => {
            done_or_refused(*id, peers::set_machine_on(shared, machine, *on))
        }
        R::SetMachineFiles { id, machine, on } => {
            done_or_refused(*id, peers::set_machine_files(shared, machine, *on))
        }
        R::SendTextKey {
            id,
            machine,
            password,
            key_file,
        } => done_or_refused(
            *id,
            peers::send_text_key(shared, machine, &password.0, key_file),
        ),
        R::ShowPairingCode { id } => done_or_refused(*id, peers::show_code(shared)),
        R::PairWith { id, machine, code } => {
            done_or_refused(*id, peers::pair_with(shared, machine, code))
        }
        R::Query(_)
        | R::AskPeers(_)
        | R::File { .. }
        | R::MoreRows { .. }
        | R::Cancel { .. }
        | R::PreviewText { .. }
        | R::PreviewPage { .. }
        | R::PreviewFrom { .. }
        | R::ReadText { .. }
        | R::StopPreview { .. }
        | R::AddNetworkFolder { .. }
        | R::SignInToNetworkFolder { .. } => return None,
        R::RetryWork { id }
        | R::DeleteImageData { id }
        | R::SetImageProtection { id, .. }
        | R::UnlockImages { id, .. }
        | R::SetAskPassword { id, .. }
        | R::LockImages { id } => {
            done_or_refused(*id, crate::images_requests::request(shared, req))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use index_store::{Change, Index, NewEntry, VolumeInfo};

    fn index_of(files: u64) -> Index {
        let index = Index::new();
        let info = VolumeInfo {
            id: VolumeId(1),
            root: "C:\\".into(),
            separator: '\\',
            label: "test".into(),
            root_key: 0,
        };
        index.add_volume(info).unwrap();
        index
            .apply(VolumeId(1), files_sized(1..files + 1, 1))
            .unwrap();
        index
    }

    fn files_sized(keys: std::ops::Range<u64>, size: u64) -> Vec<Change> {
        let file = |key| {
            Change::Upsert(NewEntry {
                key,
                parent: 0,
                name: format!("{key}.txt"),
                size,
                modified: 1,
                created: 1,
                is_dir: false,
                hidden: false,
                system: false,
            })
        };
        keys.map(file).collect()
    }

    fn everything() -> Prepared {
        let clock = Clock {
            now: 0,
            offset_at: &|_| 0,
        };
        Prepared {
            id: 1,
            query: query_engine::parse("txt", &clock).unwrap(),
            sort: SortKey::Size,
            descending: true,
            left_out: Vec::new(),
            text: None,
        }
    }

    #[test]
    fn a_search_ends_when_told_or_after_its_time() {
        let index = index_of(10);
        let run = |stop: &Stop| settled(&index, &everything(), &Options::default(), stop);
        assert_eq!(run(&Stop::new()).unwrap().total, 10);
        assert_eq!(run(&Stop::after(Duration::ZERO)), Err(Ended::TooLong));
        let told = Stop::new();
        told.tell();
        assert_eq!(run(&told), Err(Ended::Told));
    }

    #[test]
    fn a_search_during_the_placing_of_changes_is_made_again() {
        let index = index_of(100_000);
        let over = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for size in 2..12 {
                    index.apply(VolumeId(1), files_sized(1..50_000, size));
                    std::thread::sleep(Duration::from_millis(10));
                }
                over.store(true, Ordering::Relaxed);
            });
            let (mut between, p) = (0, everything());
            while !over.load(Ordering::Relaxed) {
                let options = Options::default();
                let plain = query_engine::search(&index, &p.query, &options);
                between += u32::from(plain.settling);
                let found = settled(&index, &p, &options, &Stop::new()).unwrap();
                assert!(!found.settling);
            }
            assert!(between > 0, "no search met a batch being placed");
        });
    }

    #[test]
    fn long_rows_are_cut_and_marked_not_left_out() {
        let (n, f, cut) = cut_row("a.txt".into(), "docs".into());
        assert_eq!((n.as_str(), f.as_str(), cut), ("a.txt", "docs", false));

        let long = "x".repeat(MAX_PATH + 10);
        let (n, f, cut) = cut_row("a.txt".into(), long);
        assert!(cut);
        assert_eq!(n, "a.txt");
        assert_eq!(f.len(), MAX_PATH);

        // Cut at a character boundary: "\u{E9}" takes two bytes.
        let long = "\u{E9}".repeat(MAX_NAME);
        let (n, _, cut) = cut_row(long, String::new());
        assert!(cut);
        assert!(n.len() <= MAX_NAME && n.chars().all(|c| c == '\u{E9}'));

        let (n, _, cut) = cut_row(String::new(), "docs".into());
        assert_eq!((n.as_str(), cut), ("?", true));
    }
}
