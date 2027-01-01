//! What the window shows and what it asks the service, without the drawing,
//! so it can be tested without opening a window.
//!
//! The window feeds it [`Event`]s from the [`crate::link::Link`] and the
//! user's actions; it collects the requests to send in an outbox.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use core_protocol::message::{
    MAX_EXCLUDED, MAX_PAIRING_CODE, MAX_QUERY_TEXT, MachineState, MachineStatus, Notice,
    PluginState, Query, RESCAN_MINUTES, RequestId, ResultRow, RowRange, ServiceReply, Setting,
    SettingValue, Sort, SortKey, Source, SourceState, SourceStatus, Status, TrayRequest,
};

use crate::appearance::State;
use crate::format;
use crate::format::{count, plural};
use crate::link::Event;
use crate::peer_table::{By, PeerTable};
use crate::rows::{Places, TallRows};
use crate::saved::Saved;
use crate::selection::file_of;
pub use network::{Opened, Step};

mod excluded;
mod images;
mod network;
pub use images::{
    LockAlert, TEXT_LOCKED, password_strength, plugin_line, protection_kind, protection_text,
};

/// What a saved search can keep from the last time it was used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    Sort,
    Columns,
}

/// Rows asked for at a time.
pub const CHUNK: u32 = 200;
/// The most chunks on their way at once while rows are gathered for an
/// action.
const GATHER: usize = 5;

/// What [`Model::gather`] has.
#[derive(Debug, Clone, PartialEq)]
pub enum Gathered {
    /// Some rows have not arrived yet.
    Waiting,
    All(Vec<ResultRow>),
    /// The list no longer has all of these places.
    Gone,
}
/// How often the window asks for the sources' state.
pub const STATUS_EVERY: Duration = Duration::from_secs(1);
/// While files change on disk, the search shown is sent again at most this
/// often, to show the changes.
pub const REFRESH_EVERY: Duration = Duration::from_secs(5);
/// A status request without answer for this long is asked again.
const STATUS_GIVE_UP: Duration = Duration::from_secs(5);

/// Whether the window can talk to the service.
#[derive(Debug, Clone, PartialEq)]
pub enum Connection {
    /// Not yet, or no longer, with the reason for the user.
    Waiting(String),
    Connected,
}

/// One search plugin's rows for the search shown, under its name.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginPart {
    pub name: String,
    pub rows: Vec<ResultRow>,
    /// The plugin has nothing more for this search.
    pub done: bool,
}

impl PluginPart {
    /// The group's title: the name and, once it is done, the count.
    pub fn heading(&self) -> String {
        if !self.done {
            format!("{} (searching)", self.name)
        } else {
            format!("{} ({})", self.name, self.rows.len())
        }
    }
}

/// A paired machine's state in Settings > Network.
pub fn machine_state(state: MachineState) -> (State, &'static str) {
    match state {
        MachineState::Connected => (State::Fine, "Connected"),
        MachineState::Offline => (State::Warning, "Offline"),
        MachineState::Unpaired => (State::Warning, "Unpaired"),
        MachineState::NotAnswering => (State::Warning, "Not answering"),
        MachineState::PairAgain => (State::Warning, "Pair again"),
        MachineState::OtherVersion => (State::Warning, "Different version"),
    }
}

/// What the state means and what to do; nothing for a connected machine.
pub fn machine_state_why(state: MachineState) -> Option<&'static str> {
    match state {
        MachineState::Connected => None,
        MachineState::Offline => {
            Some("The other computer is off, not on this network, or not sharing.")
        }
        MachineState::Unpaired => {
            Some("The other computer removed this pairing. Unpair, then pair again.")
        }
        MachineState::NotAnswering => {
            Some("The other computer is on, but its firewall may be blocking CenterSearch.")
        }
        MachineState::PairAgain => {
            Some("CenterSearch was reinstalled on the other computer. Unpair, then pair again.")
        }
        MachineState::OtherVersion => {
            Some("Install the same CenterSearch version on both computers.")
        }
    }
}

/// What a search finds on a paired computer.
pub fn machine_finds_text(m: &MachineStatus) -> &'static str {
    if m.text {
        "File names and text"
    } else {
        "File names only"
    }
}

/// Shown where the pairing code is, after another one was typed on the
/// other computer. `shows`: it can be tried again with the code shown.
pub fn no_match_text(shows: bool) -> &'static str {
    if shows {
        "The code typed on the other computer did not match. Type the code shown here again."
    } else {
        "The code typed on the other computer did not match. Show a new pairing code and type that."
    }
}

/// Shown when a "Pair…" got no answer because the service went away.
pub const NO_PAIR_ANSWER: &str = "The service did not answer. Try again.";

/// The time a pairing code still shows: `1:59`.
pub fn code_time_text(seconds: u32) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// A row's folder and name as one path, joined the way its machine
/// writes paths.
pub fn full_path(row: &ResultRow) -> String {
    let sep = if row.folder.contains('\\') { '\\' } else { '/' };
    if row.folder.is_empty() || row.folder.ends_with(sep) {
        format!("{}{}", row.folder, row.name)
    } else {
        format!("{}{sep}{}", row.folder, row.name)
    }
}

pub struct Model {
    pub connection: Connection,
    /// The search plugins' rows for the search shown, in the order their
    /// first rows arrived.
    plugin_parts: Vec<PluginPart>,
    /// The paired computers' rows for the search shown.
    pub peers: PeerTable,
    /// The search text the plugin parts belong to. A search of the same
    /// text (a refresh, another order) keeps them: the service does not
    /// ask the plugins again.
    parts_text: Option<String>,
    /// The service's last status; `None` until the first one arrives.
    pub status: Option<Status>,
    /// What a new source has taken the place of, until the next request.
    pub replaced: Option<String>,
    /// The text in the search box.
    pub text: String,
    /// The order of the results.
    sort: Sort,
    /// Settings > Search > "Show files on disconnected drives".
    offline: bool,
    /// Settings is shown instead of the search box and the results.
    settings: bool,
    /// The search shown, if any.
    query: Option<RequestId>,
    /// Matches of the search shown.
    pub total: u64,
    /// The rows that have the matching line under their name.
    tall: TallRows,
    /// The service still looks files up by their text: another answer
    /// from the first row on follows.
    text_comes: bool,
    rows: HashMap<u32, ResultRow>,
    /// Chunks (by first row) asked for and not yet answered or answered.
    asked: HashSet<u32>,
    /// The chunks that have arrived, also when they held fewer rows.
    answered: HashSet<u32>,
    /// Why the search term could not be read.
    pub query_error: Option<String>,
    /// The service has finished the search shown.
    done: bool,
    /// The last thing to tell the user from a settings action or a notice.
    pub message: Option<String>,
    /// What the service says unasked, such as a plugin it disabled.
    pub notice: Option<String>,
    /// Why the last "Pair…" did not pair, shown next to it.
    pub pair_message: Option<String>,
    /// The "Pair…" request that has no answer yet.
    pair_asked: Option<u64>,
    /// The network folder being opened.
    network: network::Network,
    /// The alert's "Unlock" that has no answer yet, and why the last one
    /// was refused.
    unlock_asked: Option<u64>,
    unlock_refused: Option<String>,
    /// "Not now": the lock the alert is hidden for, by its time.
    alert_hidden: u64,
    /// The first-start question was answered in this window, so it is not
    /// shown again while the service records the answer.
    answered_here: bool,
    /// Entries in the index at the last status, to refresh the search when
    /// they change.
    entries: u64,
    /// Each source's section, whether it is being indexed and whether it is
    /// offline, at the last status: a change refreshes the search at once.
    shape: Vec<(u32, bool, bool)>,
    /// When the search was last sent.
    sent_at: Option<Instant>,
    /// A refreshed search is on its way: the rows of the one before stay
    /// shown until its first answer, so the list does not go blank.
    replacing: bool,
    /// A refresh is waiting: at once once the search has finished (sources
    /// or scans changed) ...
    refresh_now: bool,
    /// ... or once REFRESH_EVERY has also passed (only entries changed).
    refresh_later: bool,
    /// No refresh now: the rows shown are being worked with.
    held: bool,
    /// Raised whenever the rows shown are replaced, so the window can drop
    /// its selection.
    pub generation: u64,
    next_id: RequestId,
    status_asked: Option<(RequestId, Instant)>,
    status_last: Option<Instant>,
    /// The last request that changed the excluded folders or plugins of a
    /// source, until a status asked for after it arrives.
    exclusions_changed: HashMap<u32, RequestId>,
    outbox: Vec<TrayRequest>,
    /// The user's saved searches.
    saved: Saved,
    /// The saved searches changed since `searches.toml` was last written.
    saved_changed: bool,
    /// The saved search whose sort and columns the search box shows: the
    /// first one typed in it.
    view_owner: Option<usize>,
    /// Column widths for the window to take: those kept by a saved search
    /// just typed.
    columns_out: Option<crate::columns::Widths>,
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

impl Model {
    pub fn new() -> Self {
        Self {
            connection: Connection::Waiting("Connecting to the CenterSearch service.".into()),
            plugin_parts: Vec::new(),
            peers: PeerTable::default(),
            parts_text: None,
            status: None,
            replaced: None,
            text: String::new(),
            sort: Sort {
                key: SortKey::Relevance,
                descending: false,
            },
            offline: false,
            settings: false,
            query: None,
            total: 0,
            tall: TallRows::default(),
            text_comes: false,
            rows: HashMap::new(),
            asked: HashSet::new(),
            answered: HashSet::new(),
            query_error: None,
            done: false,
            message: None,
            notice: None,
            pair_message: None,
            pair_asked: None,
            network: network::Network::default(),
            unlock_asked: None,
            unlock_refused: None,
            alert_hidden: 0,
            answered_here: false,
            entries: 0,
            shape: Vec::new(),
            sent_at: None,
            replacing: false,
            refresh_now: false,
            refresh_later: false,
            held: false,
            generation: 0,
            next_id: 0,
            status_asked: None,
            status_last: None,
            exclusions_changed: HashMap::new(),
            outbox: Vec::new(),
            saved: Saved::default(),
            saved_changed: false,
            view_owner: None,
            columns_out: None,
        }
    }

    fn id(&mut self) -> RequestId {
        self.next_id += 1;
        self.next_id
    }

    /// The requests to send now.
    pub fn take_outbox(&mut self) -> Vec<TrayRequest> {
        std::mem::take(&mut self.outbox)
    }

    fn connected(&self) -> bool {
        self.connection == Connection::Connected
    }

    /// Asks for the status when it is due.
    pub fn tick(&mut self, now: Instant) {
        if !self.connected() {
            return;
        }
        self.maybe_refresh();
        if self
            .status_asked
            .is_some_and(|(_, at)| now.duration_since(at) < STATUS_GIVE_UP)
        {
            return;
        }
        if self
            .status_last
            .is_some_and(|at| now.duration_since(at) < STATUS_EVERY)
        {
            return;
        }
        self.ask_status(now);
    }

    /// Whether the service, connected now, reaches this paired computer.
    pub fn is_online(&self, machine: &str) -> bool {
        self.connected()
            && self.status_last.is_some()
            && self.status.as_ref().is_some_and(|s| {
                let mut machines = s.peers.machines.iter();
                machines
                    .any(|m| m.paired && m.state == MachineState::Connected && m.name == machine)
            })
    }

    fn ask_status(&mut self, now: Instant) {
        let id = self.id();
        self.status_asked = Some((id, now));
        self.outbox.push(TrayRequest::Status { id });
    }

    pub fn on_event(&mut self, event: Event) {
        match event {
            Event::Connected => {
                self.pair_unanswered();
                self.connection = Connection::Connected;
                self.status_asked = None;
                self.status_last = None;
                self.ask_status(Instant::now());
                self.query = None;
                // A new connection asks the plugins afresh.
                self.parts_text = None;
                self.send_query(false);
            }
            Event::NotConnected(why) => {
                self.pair_unanswered();
                self.connection = Connection::Waiting(why);
                self.status_asked = None;
            }
            Event::Reply(r) => self.on_reply(r),
        }
    }

    fn on_reply(&mut self, reply: ServiceReply) {
        self.network_reply(&reply);
        match reply {
            ServiceReply::Status(mut s) => {
                self.keep_exclusions(&mut s);
                if self.status_asked.is_some_and(|(id, _)| id == s.id) {
                    self.status_asked = None;
                    self.status_last = Some(Instant::now());
                }
                let entries = entries_searched(&s.sources);
                if let Some(old) = &self.status
                    && let Some(line) = replaced_text(&old.sources, &s.sources)
                {
                    self.replaced = Some(line);
                }
                let shape: Vec<(u32, bool, bool)> = s
                    .sources
                    .iter()
                    .map(|d| {
                        (
                            d.volume,
                            d.state == SourceState::Updating,
                            matches!(d.state, SourceState::Offline { .. }),
                        )
                    })
                    .collect();
                // The search shown is sent again when sources were added or
                // removed, a scan started or finished, or a source went
                // offline or came back: at once. When only
                // the entry count changed (files changed on disk): at most
                // every REFRESH_EVERY. Not on the first status: the search
                // was just sent.
                // A refresh not allowed yet (the search is still running, or
                // the last one was sent under REFRESH_EVERY ago) is kept
                // and sent later by `maybe_refresh`, never dropped.
                if let Some(before) = &self.status {
                    self.refresh_now |= shape != self.shape;
                    // Files found by their text come or go.
                    self.refresh_now |= before.images.locked != s.images.locked;
                    if before.images.locked_at != s.images.locked_at {
                        self.unlock_refused = None;
                    }
                    self.refresh_later |= entries != self.entries;
                }
                self.entries = entries;
                self.shape = shape;
                // Turned off, or not reached: not shown.
                self.peers.keep(|name| {
                    let shown = |m: &MachineStatus| {
                        m.paired && m.on && m.state == MachineState::Connected && m.name == name
                    };
                    s.peers.on && s.peers.machines.iter().any(shown)
                });
                let asked = self.peers.query.is_some();
                let ask = s.peers.on != asked && self.query.is_some();
                self.status = Some(s);
                self.maybe_refresh();
                // Sharing was turned on or off, or this is the first status.
                if ask && self.peers.query.is_some() == asked {
                    self.ask_peers();
                }
            }
            ServiceReply::Results(r) if Some(r.query) == self.peers.query => {
                if let Source::Peer { machine } = r.source {
                    self.peers.answer(machine, r.total, r.rows);
                }
            }
            ServiceReply::AllDone { query } if Some(query) == self.peers.query => {
                self.peers.end();
            }
            ServiceReply::Results(r) if Some(r.query) == self.query => {
                if let Source::Plugin { name } = &r.source {
                    let part = self.part(name.clone());
                    // The first rows replace what it gave before.
                    if r.first_row == 0 {
                        part.rows = r.rows;
                        part.done = false;
                    } else {
                        part.rows.extend(r.rows);
                    }
                    return;
                }
                if r.source != Source::Local {
                    return;
                }
                // A search shown again: its rows stay until the files found
                // by their text are in too, so none goes and comes back.
                if self.replacing && r.text_comes {
                    self.text_comes = true;
                    return;
                }
                if std::mem::replace(&mut self.text_comes, r.text_comes) && !r.text_comes {
                    // The files found by their text joined the list: the
                    // rows below the first ones moved.
                    self.asked = HashSet::from([0]);
                    self.answered.clear();
                    if r.lines && !self.replacing {
                        self.rows.clear();
                        self.tall.clear();
                        self.generation += 1;
                    }
                }
                self.take_over();
                self.total = r.total;
                self.answered.insert(r.first_row);
                let tall: Vec<bool> = r.rows.iter().map(|row| row.line.is_some()).collect();
                self.tall.arrived(r.first_row, &tall);
                for (i, row) in r.rows.into_iter().enumerate() {
                    self.rows.insert(r.first_row + i as u32, row);
                }
            }
            ServiceReply::QueryError {
                query,
                word,
                message,
            } if Some(query) == self.query => {
                let message = search_error(&word, message);
                self.take_over();
                self.query_error = Some(message);
                self.done = true;
            }
            ServiceReply::SourceDone { query, source } if Some(query) == self.query => {
                let Source::Plugin { name } = source else {
                    return;
                };
                // A plugin that had no rows gets no part.
                let mut parts = self.plugin_parts.iter_mut();
                if let Some(p) = parts.find(|p| p.name == name) {
                    p.done = true;
                }
            }
            ServiceReply::AllDone { query } if Some(query) == self.query => {
                self.take_over();
                self.done = true;
                for p in &mut self.plugin_parts {
                    p.done = true;
                }
                self.maybe_refresh();
            }
            ServiceReply::Notice(Notice::WorkerDisabled { worker, reason }) => {
                self.notice = Some(format!("The plugin {worker} was disabled. {reason}"));
            }
            ServiceReply::Done { id } => {
                if self.pair_asked == Some(id) {
                    self.pair_asked = None;
                }
                if self.unlock_asked == Some(id) {
                    self.unlock_asked = None;
                }
                self.ask_status(Instant::now());
            }
            ServiceReply::Refused { id, message } if self.unlock_asked == Some(id) => {
                self.unlock_asked = None;
                self.unlock_refused = Some(message);
                self.ask_status(Instant::now());
            }
            ServiceReply::Refused { id, message } if self.pair_asked == Some(id) => {
                self.pair_asked = None;
                self.pair_message = Some(message);
                self.ask_status(Instant::now());
            }
            ServiceReply::Refused { message, .. } => {
                self.message = Some(message);
                // A refused first-start answer is asked again.
                self.answered_here = false;
                self.ask_status(Instant::now());
            }
            ServiceReply::Notice(Notice::DriveForgetSoon { label, days, .. }) => {
                self.notice = Some(format!(
                    "The drive {label} is not connected. Its files are removed from the \
                     index in {} unless it is connected before.",
                    plural(days as u64, "day", "days")
                ));
            }
            _ => {}
        }
    }

    /// While `on`, a waiting refresh is kept back: several rows are selected,
    /// a menu is open, or an action waits for its rows.
    pub fn hold(&mut self, on: bool) {
        self.held = on;
    }

    /// Sends the search shown again when a refresh is waiting and allowed:
    /// the search has finished, and for a change in entries only,
    /// REFRESH_EVERY has passed since it was sent.
    fn maybe_refresh(&mut self) {
        if self.query.is_none() {
            self.refresh_now = false;
            self.refresh_later = false;
            return;
        }
        if !self.done || self.held {
            return;
        }
        let due = self.sent_at.is_none_or(|at| at.elapsed() >= REFRESH_EVERY);
        if self.refresh_now || (self.refresh_later && due) {
            self.send_query(true);
        }
    }

    /// The search box changed. An empty box shows nothing.
    pub fn search(&mut self, text: &str) {
        self.text = text.to_owned();
        self.apply_view();
        self.send_query(false);
    }

    /// When the first saved search in the box is another one than before,
    /// its kept sort and column widths are shown. When none is left, what
    /// is shown stays.
    fn apply_view(&mut self) {
        let owner = self.saved.view_owner(&self.text);
        if owner == self.view_owner {
            return;
        }
        self.view_owner = owner;
        if owner.is_some() {
            if let Some(s) = self.saved.sort_for(&self.text) {
                self.sort = s;
            }
            self.columns_out = self.saved.columns_for(&self.text);
        }
    }

    /// The user's saved searches.
    pub fn saved(&self) -> &Saved {
        &self.saved
    }

    /// The saved searches read from `searches.toml` at start.
    pub fn set_saved(&mut self, saved: Saved) {
        self.saved = saved;
        self.view_owner = None;
    }

    /// Whether the saved searches changed since this was last asked: they
    /// are then written to `searches.toml`.
    pub fn take_saved_changed(&mut self) -> bool {
        std::mem::take(&mut self.saved_changed)
    }

    /// The line under the search box: what its shortcuts stand for.
    pub fn explain(&self) -> String {
        self.saved.explain(&self.text)
    }

    /// Saves a search, with a shortcut if one is given.
    pub fn save_search(&mut self, text: &str, shortcut: Option<&str>) -> Result<(), String> {
        let before = self.saved.for_search(&self.text).ok();
        self.saved.add(text, shortcut)?;
        if self.saved.for_search(&self.text).ok() == before {
            self.saved_changed = true;
            self.view_owner = self.saved.view_owner(&self.text);
        } else {
            // The search shown uses the new keyword.
            self.after_saved_change();
        }
        Ok(())
    }

    /// "Saved": puts saved search `i` in the box, by its shortcut if it has
    /// one, so more can be typed after it.
    pub fn choose_saved(&mut self, i: usize) {
        let Some(s) = self.saved.searches.get(i) else {
            return;
        };
        let text = match s.keyword() {
            Some(n) => format!("{n}: "),
            None => s.text.clone(),
        };
        self.search(&text);
    }

    /// Settings > Search > Saved searches: a changed text or shortcut. The search
    /// shown is sent again with it.
    pub fn change_saved(
        &mut self,
        i: usize,
        text: &str,
        shortcut: Option<&str>,
    ) -> Result<(), String> {
        self.saved.change(i, text, shortcut)?;
        self.after_saved_change();
        Ok(())
    }

    /// Settings > Search > Saved searches: Remove. Ask first with
    /// [`Saved::users_of`].
    pub fn remove_saved(&mut self, i: usize) {
        if i < self.saved.searches.len() {
            self.saved.remove(i);
            self.after_saved_change();
        }
    }

    /// Settings > Search > Saved searches: a tick for keeping the sort or the
    /// columns. Unticked, what was kept goes.
    pub fn set_keep(&mut self, i: usize, what: Keep, on: bool) {
        let Some(s) = self.saved.searches.get_mut(i) else {
            return;
        };
        match what {
            Keep::Sort => {
                s.keep_sort = on;
                if !on {
                    s.sort = None;
                }
            }
            Keep::Columns => {
                s.keep_columns = on;
                if !on {
                    s.columns = None;
                }
            }
        }
        self.saved_changed = true;
    }

    /// Settings: the tick a newly saved search starts with.
    pub fn set_keep_view(&mut self, on: bool) {
        self.saved.keep_view = on;
        self.saved_changed = true;
    }

    fn after_saved_change(&mut self) {
        self.saved_changed = true;
        self.view_owner = self.saved.view_owner(&self.text);
        if self.query.is_some() || self.query_error.is_some() {
            self.send_query(true);
        }
    }

    /// The column widths changed (a drag ended): kept for the first saved
    /// search in the box when it keeps its columns.
    pub fn remember_columns(&mut self, widths: crate::columns::Widths) {
        if self.saved.remember_columns(&self.text, widths) {
            self.saved_changed = true;
        }
    }

    /// Column widths kept by a saved search just typed, for the window.
    pub fn take_columns(&mut self) -> Option<crate::columns::Widths> {
        self.columns_out.take()
    }

    /// The order of the results.
    pub fn sort(&self) -> Sort {
        self.sort
    }

    /// Sorts the results another way: the search shown is sent again in
    /// that order. The same order again sends nothing. Kept for the first
    /// saved search in the box when it keeps its sort.
    pub fn set_sort(&mut self, sort: Sort) {
        if sort == self.sort {
            return;
        }
        if self.saved.remember_sort(&self.text, sort) {
            self.saved_changed = true;
        }
        self.sort = sort;
        if self.query.is_some() {
            self.send_own_query(false);
        }
    }

    /// Whether results from offline drives and network folders are shown.
    pub fn offline(&self) -> bool {
        self.offline
    }

    /// Ticks or unticks "Show files on disconnected drives": the search shown
    /// is sent again. The same value again sends nothing.
    pub fn set_offline(&mut self, on: bool) {
        if on == self.offline {
            return;
        }
        self.offline = on;
        if self.query.is_some() {
            self.send_own_query(false);
        }
    }

    /// Whether Settings is shown. While it is, there is no search box.
    pub fn in_settings(&self) -> bool {
        self.settings
    }

    /// "Settings" (`true`) or "Back to search" (`false`). The search text
    /// and its results stay as they were; no search is sent.
    pub fn show_settings(&mut self, on: bool) {
        self.settings = on;
    }

    /// The first answer to a refreshed search: the rows of the search
    /// before it go. Their heights stay until the new rows come, so that
    /// none jumps.
    fn take_over(&mut self) {
        if self.replacing {
            self.replacing = false;
            self.rows.clear();
            self.total = 0;
            self.generation += 1;
        }
    }

    /// The part of the plugin `name`, made when its first rows arrive.
    fn part(&mut self, name: String) -> &mut PluginPart {
        let found = self.plugin_parts.iter().position(|p| p.name == name);
        let i = match found {
            Some(i) => i,
            None => {
                self.plugin_parts.push(PluginPart {
                    name,
                    rows: Vec::new(),
                    done: false,
                });
                self.plugin_parts.len() - 1
            }
        };
        &mut self.plugin_parts[i]
    }

    /// The search plugins' rows for the search shown.
    pub fn plugin_parts(&self) -> &[PluginPart] {
        &self.plugin_parts
    }

    /// Sorts the paired computers' table; see [`PeerTable::set_sort`].
    pub fn sort_peers(&mut self, by: By, descending: bool) {
        if self.peers.set_sort(by, descending) {
            self.ask_peers();
        }
    }

    /// Asks the paired computers for the search shown, in place of the one
    /// before.
    fn ask_peers(&mut self) {
        if let Some(query) = self.peers.query.take() {
            self.outbox.push(TrayRequest::Cancel { query });
        }
        let on = self.status.as_ref().is_some_and(|s| s.peers.on);
        if self.query.is_none() || !on {
            self.peers.begin(None);
            return;
        }
        let id = self.id();
        self.peers.begin(Some(id));
        let search = self.search_text();
        self.outbox.push(TrayRequest::AskPeers(Query {
            id,
            text: search.text,
            filters: Vec::new(),
            shortcuts: search.shortcuts,
            sort: self.peers.asks(),
            rows: RowRange {
                start: 0,
                end: CHUNK,
            },
            include_offline: false,
        }));
    }

    /// Sends the search for the text in the box to the service and the
    /// paired computers, cancelling the one before. `keep`: the rows shown
    /// stay until the first answer (a refresh of the same text).
    fn send_query(&mut self, keep: bool) {
        self.send_own_query(keep);
        self.ask_peers();
    }

    fn send_own_query(&mut self, keep: bool) {
        if let Some(old) = self.query.take() {
            self.outbox.push(TrayRequest::Cancel { query: old });
        }
        self.replacing = keep;
        self.refresh_now = false;
        self.refresh_later = false;
        if !keep {
            self.total = 0;
            self.tall.clear();
            self.rows.clear();
            self.generation += 1;
        }
        if self.parts_text.as_deref() != Some(self.text.as_str()) || !self.connected() {
            self.plugin_parts.clear();
            self.parts_text = Some(self.text.clone());
        }
        self.asked.clear();
        self.answered.clear();
        self.text_comes = false;
        self.query_error = None;
        self.done = false;
        if self.text.trim().is_empty() || !self.connected() {
            self.take_over();
            return;
        }
        if self.text.len() > MAX_QUERY_TEXT {
            self.take_over();
            self.query_error = Some(format!(
                "The search is longer than {} KB. Shorten it.",
                MAX_QUERY_TEXT / 1024
            ));
            self.done = true;
            return;
        }
        let shortcuts = match self.saved.for_search(&self.text) {
            Ok(s) => s,
            Err(e) => {
                self.take_over();
                self.query_error = Some(e);
                self.done = true;
                return;
            }
        };
        let id = self.id();
        self.query = Some(id);
        self.sent_at = Some(Instant::now());
        self.asked.insert(0);
        self.outbox.push(TrayRequest::Query(Query {
            id,
            text: self.text.clone(),
            filters: Vec::new(),
            shortcuts,
            sort: self.sort,
            rows: RowRange {
                start: 0,
                end: CHUNK,
            },
            include_offline: self.offline,
        }));
    }

    /// The text of the search shown, with the saved searches it uses.
    pub fn search_text(&self) -> core_protocol::message::SearchText {
        core_protocol::message::SearchText {
            text: self.text.clone(),
            shortcuts: self.saved.for_search(&self.text).unwrap_or_default(),
        }
    }

    /// Whether a search is shown.
    pub fn searching(&self) -> bool {
        self.query.is_some()
    }

    /// Whether the service has finished the search shown.
    pub fn answered(&self) -> bool {
        self.query.is_some() && self.done
    }

    /// Whether the total shown is a finished answer: the search shown has
    /// finished, or it is being refreshed and the earlier answer still
    /// shows. "No matches." is shown only then.
    pub fn total_known(&self) -> bool {
        self.answered() || (self.query.is_some() && self.replacing)
    }

    /// The row at this position, if it has arrived.
    pub fn row(&self, i: u32) -> Option<&ResultRow> {
        self.rows.get(&i)
    }

    /// Where the rows stand: `step` is a row of one line with the space
    /// under it, `line` what a second line adds.
    pub fn places(&self, step: f32, line: f32) -> Places<'_> {
        let total = u32::try_from(self.total).unwrap_or(u32::MAX);
        Places::new(&self.tall, total, step, line)
    }

    /// The place of a file among the rows that have arrived.
    pub fn row_of(&self, file: &Path) -> Option<u32> {
        let mut rows = self.rows.iter();
        rows.find(|(_, r)| file_of(r) == file).map(|(i, _)| *i)
    }

    /// The rows on screen: asks for the chunks not yet asked for.
    pub fn show_rows(&mut self, start: u32, end: u32) {
        let Some(query) = self.query else { return };
        let end = end.min(u32::try_from(self.total).unwrap_or(u32::MAX));
        let mut chunk = start / CHUNK * CHUNK;
        while chunk < end {
            if self.asked.insert(chunk) {
                self.outbox.push(TrayRequest::MoreRows {
                    query,
                    rows: RowRange {
                        start: chunk,
                        end: chunk + CHUNK,
                    },
                });
            }
            chunk += CHUNK;
        }
    }

    /// The rows at these places, once every one has arrived. The chunks
    /// not yet asked for are asked for, [`GATHER`] at a time.
    pub fn gather(&mut self, places: &[std::ops::Range<u32>]) -> Gathered {
        if self.query.is_none() {
            return Gathered::Gone;
        }
        let mut waiting = self.asked.difference(&self.answered).count();
        let mut all = true;
        for r in places {
            if self.total_known() && u64::from(r.end) > self.total {
                return Gathered::Gone;
            }
            for chunk in (r.start / CHUNK * CHUNK..r.end).step_by(CHUNK as usize) {
                if self.answered.contains(&chunk) {
                    continue;
                }
                all = false;
                if waiting >= GATHER {
                    return Gathered::Waiting;
                }
                if !self.asked.contains(&chunk) {
                    self.show_rows(chunk, chunk + 1);
                    waiting += 1;
                }
            }
        }
        if !all {
            return Gathered::Waiting;
        }
        let rows = places.iter().flat_map(Clone::clone);
        match rows.map(|i| self.rows.get(&i).cloned()).collect() {
            Some(rows) => Gathered::All(rows),
            None => Gathered::Gone,
        }
    }

    /// A new request: what was said before is over.
    fn clear_messages(&mut self) {
        self.message = None;
        self.notice = None;
        self.replaced = None;
    }

    /// "Add drive": `root` is the drive's top folder.
    pub fn add_drive(&mut self, root: String) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::AddDrive { id, root });
    }

    /// "Add folder".
    pub fn add_folder(&mut self, path: String) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::AddFolder { id, path });
    }

    /// The rescan interval of a network source (Linux).
    pub fn set_rescan_minutes(&mut self, volume: u32, minutes: u32) {
        self.clear_messages();
        let minutes = minutes.clamp(*RESCAN_MINUTES.start(), *RESCAN_MINUTES.end());
        let id = self.id();
        self.outbox.push(TrayRequest::SetRescanMinutes {
            id,
            volume,
            minutes,
        });
        // Shown at once; the next status confirms it.
        if let Some(s) = self
            .status
            .as_mut()
            .and_then(|s| s.sources.iter_mut().find(|s| s.volume == volume))
        {
            s.rescan_minutes = minutes;
        }
    }

    /// "Remove" next to a source.
    pub fn remove(&mut self, volume: u32) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::RemoveSource { id, volume });
    }

    /// A plugin's switch: enabled or disabled.
    pub fn set_plugin_on(&mut self, plugin: &str, on: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetPluginOn {
            id,
            plugin: plugin.to_owned(),
            on,
        });
        // Shown at once; the next status confirms it.
        if let Some(p) = self.plugin_mut(plugin) {
            p.on = on;
            p.reason.clear();
            p.activity = if on { "Starting".into() } else { String::new() };
            p.state = if on {
                PluginState::Starting
            } else {
                PluginState::Off
            };
        }
    }

    /// Settings > Network > "Share search with paired computers".
    pub fn set_peers_on(&mut self, on: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetPeersOn { id, on });
        // Shown at once; the next status confirms it.
        if let Some(s) = &mut self.status {
            s.peers.on = on;
        }
    }

    /// Settings > Network > "Maximum paired computers" and "Maximum results
    /// per computer".
    pub fn set_peer_limits(&mut self, machines: u32, rows: u32) {
        self.clear_messages();
        let id = self.id();
        self.outbox
            .push(TrayRequest::SetPeerLimits { id, machines, rows });
        // Shown at once; the next status confirms it.
        if let Some(s) = &mut self.status {
            s.peers.most = machines;
            s.peers.rows = rows;
        }
    }

    /// "Include in search" next to a paired machine.
    pub fn set_machine_on(&mut self, machine: &str, on: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetMachineOn {
            id,
            machine: machine.to_owned(),
            on,
        });
    }

    /// "Allow opening and copying files" next to a paired machine.
    pub fn set_machine_files(&mut self, machine: &str, on: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetMachineFiles {
            id,
            machine: machine.to_owned(),
            on,
        });
    }

    /// Settings > Network > "Show pairing code".
    pub fn show_pairing_code(&mut self) {
        self.clear_messages();
        self.pair_message = None;
        let id = self.id();
        self.outbox.push(TrayRequest::ShowPairingCode { id });
    }

    /// "Pair…" next to a machine that is not paired, with the code the
    /// other machine shows. An empty code is not sent.
    pub fn pair_with(&mut self, machine: &str, code: &str) {
        self.pair_message = None;
        let code = code.trim();
        if code.is_empty() || !self.connected() {
            return;
        }
        if code.len() > MAX_PAIRING_CODE {
            self.pair_message = Some(
                "A pairing code is 8 digits. Type the code that the other computer shows.".into(),
            );
            return;
        }
        let id = self.id();
        self.pair_asked = Some(id);
        self.outbox.push(TrayRequest::PairWith {
            id,
            machine: machine.to_owned(),
            code: code.to_owned(),
        });
    }

    /// The connection to the service ended or began anew: a pairing sent
    /// over the one before gets no answer.
    fn pair_unanswered(&mut self) {
        self.network_unanswered();
        self.unlock_asked = None;
        if self.pair_asked.take().is_some() {
            self.pair_message = Some(NO_PAIR_ANSWER.into());
        }
    }

    /// A pairing was sent and has no answer yet.
    pub fn pairing_waits(&self) -> bool {
        self.pair_asked.is_some()
    }

    /// Settings > Network > "Unlock text search…": the password, the key
    /// file or both of a paired machine, sent to it.
    pub fn send_text_key(&mut self, machine: &str, password: &str, key_file: &str) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SendTextKey {
            id,
            machine: machine.to_owned(),
            password: core_protocol::images::Password(password.to_owned()),
            key_file: key_file.to_owned(),
        });
    }

    /// "Unpair" next to a paired machine.
    pub fn unpair(&mut self, machine: &str) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::Unpair {
            id,
            machine: machine.to_owned(),
        });
    }

    /// One of a plugin's settings.
    pub fn set_plugin_setting(&mut self, plugin: &str, key: &str, value: SettingValue) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetPluginSetting {
            id,
            plugin: plugin.to_owned(),
            setting: Setting {
                key: key.to_owned(),
                value: value.clone(),
            },
        });
        if let Some(s) = self
            .plugin_mut(plugin)
            .and_then(|p| p.settings.iter_mut().find(|s| s.key == key))
        {
            s.value = value;
        }
    }

    fn plugin_mut(&mut self, plugin: &str) -> Option<&mut core_protocol::message::PluginStatus> {
        self.status
            .as_mut()
            .and_then(|s| s.plugins.iter_mut().find(|p| p.folder == plugin))
    }

    /// The two switches of Settings > Indexing.
    pub fn set_indexing(&mut self, fixed_drives: bool, add_new_fixed_drives: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox.push(TrayRequest::SetIndexing {
            id,
            fixed_drives,
            add_new_fixed_drives,
        });
        // Shown at once; the next status confirms it.
        if let Some(s) = &mut self.status {
            s.fixed_drives = fixed_drives;
            s.add_new_fixed_drives = add_new_fixed_drives;
            s.first_start_answered = true;
        }
    }

    /// Turns the ignore list of a whole drive on or off.
    pub fn set_ignore_list(&mut self, volume: u32, on: bool) {
        self.clear_messages();
        let id = self.id();
        self.outbox
            .push(TrayRequest::SetIgnoreList { id, volume, on });
        // Shown at once; the next status confirms it.
        if let Some(s) = self
            .status
            .as_mut()
            .and_then(|s| s.sources.iter_mut().find(|s| s.volume == volume))
        {
            s.ignore_list = Some(on);
        }
    }

    /// A status asked for before the exclusions of a source were changed here
    /// does not know of the change: they stay as they are shown.
    fn keep_exclusions(&mut self, status: &mut Status) {
        self.exclusions_changed.retain(|_, id| *id > status.id);
        let shown = self.status.iter().flat_map(|s| &s.sources);
        for old in shown.filter(|s| self.exclusions_changed.contains_key(&s.volume)) {
            let mut sources = status.sources.iter_mut();
            if let Some(new) = sources.find(|s| s.volume == old.volume) {
                new.excluded.clone_from(&old.excluded);
                new.without_plugins.clone_from(&old.without_plugins);
            }
        }
    }

    fn source_mut(&mut self, volume: u32) -> Option<&mut SourceStatus> {
        let sources = &mut self.status.as_mut()?.sources;
        sources.iter_mut().find(|s| s.volume == volume)
    }

    /// Folders, as full paths, added to the excluded ones of a source. None
    /// is added when they are more than it can have.
    pub fn add_excluded(&mut self, volume: u32, added: Vec<String>) {
        let Some(source) = self.source_mut(volume) else {
            return;
        };
        let mut folders = source.excluded.clone();
        let mut outside = false;
        for path in added {
            let folder = excluded::below(&path, &source.folders_top);
            outside |= folder.is_none();
            // The service refuses it, and says why.
            let folder = folder.unwrap_or(path);
            excluded::add(&mut folders, folder, &source.folders_top);
        }
        if folders.len() > MAX_EXCLUDED {
            let text = format!(
                "At most {MAX_EXCLUDED} folders can be excluded from {}. Remove some, or \
                 exclude the folder that holds them.",
                source.root
            );
            self.clear_messages();
            self.message = Some(text);
            return;
        }
        if !outside {
            // Shown at once; the next status confirms it.
            source.excluded.clone_from(&folders);
        }
        self.send_excluded(volume, folders);
    }

    /// "Remove" of one excluded folder.
    pub fn remove_excluded(&mut self, volume: u32, folder: &str) {
        let Some(source) = self.source_mut(volume) else {
            return;
        };
        // Shown at once; the next status confirms it.
        source.excluded.retain(|f| f != folder);
        let folders = source.excluded.clone();
        self.send_excluded(volume, folders);
    }

    fn send_excluded(&mut self, volume: u32, folders: Vec<String>) {
        self.clear_messages();
        let id = self.id();
        self.exclusions_changed.insert(volume, id);
        self.outbox.push(TrayRequest::SetExcluded {
            id,
            volume,
            folders,
        });
    }

    /// A plugin ticked or unticked under "Exclude from plugins".
    pub fn set_without_plugin(&mut self, volume: u32, plugin: &str, without: bool) {
        let Some(source) = self.source_mut(volume) else {
            return;
        };
        // Shown at once; the next status confirms it.
        source.without_plugins.retain(|p| p != plugin);
        if without {
            source.without_plugins.push(plugin.to_owned());
        }
        let plugins = source.without_plugins.clone();
        self.clear_messages();
        let id = self.id();
        self.exclusions_changed.insert(volume, id);
        self.outbox.push(TrayRequest::SetWithoutPlugins {
            id,
            volume,
            plugins,
        });
    }

    /// Whether to ask "Index all hard drives and SSDs now?".
    pub fn ask_first_start(&self) -> bool {
        self.connected()
            && !self.answered_here
            && self
                .status
                .as_ref()
                .is_some_and(|s| !s.first_start_answered)
    }

    /// The answer to the first-start question.
    pub fn answer_first_start(&mut self, yes: bool) {
        self.answered_here = true;
        let add_new = self.status.as_ref().is_some_and(|s| s.add_new_fixed_drives);
        self.set_indexing(yes, add_new);
    }

    /// The line under the search box: what is being indexed, or why
    /// nothing can be searched.
    pub fn progress_line(&self) -> String {
        if let Connection::Waiting(why) = &self.connection {
            return why.clone();
        }
        let Some(status) = &self.status else {
            return "Connecting to the CenterSearch service.".into();
        };
        if status.sources.is_empty() {
            return "Nothing is indexed yet. Add a drive or a folder in Settings > Indexing."
                .into();
        }
        let busy: Vec<String> = status
            .sources
            .iter()
            .filter(|s| s.state == SourceState::Updating)
            .map(indexing_text)
            .collect();
        if !busy.is_empty() {
            return busy.join(" ");
        }
        let entries = entries_searched(&status.sources);
        format!(
            "{} indexed in {}.",
            plural(entries, "file or folder", "files and folders"),
            plural(status.sources.len() as u64, "location", "locations")
        )
    }
}

fn indexing_text(s: &SourceStatus) -> String {
    if s.found == 0 {
        format!("Indexing {}: starting.", s.root)
    } else {
        format!(
            "Indexing {}: {} found so far.",
            s.root,
            plural(s.found, "file or folder", "files and folders")
        )
    }
}

/// The entries searches look in: a source still being read to take the place
/// of others is not counted yet.
fn entries_searched(sources: &[SourceStatus]) -> u64 {
    let shown = sources.iter().filter(|s| s.replaces.is_empty());
    shown.map(|s| s.entries).sum()
}

/// `D:\Photos and D:\Music`: the sources `new` takes the place of. `None`
/// when it replaces none.
fn replaces_text(new: &SourceStatus, sources: &[SourceStatus]) -> Option<String> {
    const NAMED: usize = 3;
    let old: Vec<&str> = sources
        .iter()
        .filter(|s| new.replaces.contains(&s.volume))
        .map(|s| s.root.as_str())
        .collect();
    match old.as_slice() {
        [] => None,
        [one] => Some((*one).to_owned()),
        [first @ .., last] if old.len() <= NAMED => {
            Some(format!("{} and {last}", first.join(", ")))
        }
        _ => Some(format!(
            "{} and {} more",
            old[..NAMED].join(", "),
            old.len() - NAMED
        )),
    }
}

/// The sources as Settings > Indexing lists them: drives, folders, network
/// folders.
pub fn sources_grouped(sources: &[SourceStatus]) -> Vec<&SourceStatus> {
    let mut grouped: Vec<_> = sources.iter().collect();
    grouped.sort_by_key(|s| (s.network, s.folder));
    grouped
}

/// What a source is, beside its path.
pub fn source_kind(s: &SourceStatus) -> &'static str {
    match (s.network, s.folder, s.by_switch) {
        (true, ..) => "Network folder",
        (_, true, _) => "Folder",
        (_, _, true) => "Drive, added automatically",
        _ => "Drive",
    }
}

/// Why a search was not carried out. `word`: what could not be read in it,
/// if that was the reason; a message that starts with its filter names it.
fn search_error(word: &str, message: String) -> String {
    let names_it = message
        .split_once(": ")
        .is_some_and(|(filter, _)| word.contains(&format!("{filter}:")));
    match (word.is_empty(), names_it) {
        (true, _) => message,
        (_, true) => format!("{message}."),
        _ => format!("\"{word}\" cannot be read: {message}."),
    }
}

/// What there is to know about a source beside its state: the folders that
/// could not be read, those checked on a schedule, and the sources it is
/// read to take the place of.
pub fn source_notes(s: &SourceStatus, sources: &[SourceStatus]) -> Vec<String> {
    let folders = |n: u64| format::plural(n, "folder", "folders");
    let mut notes = Vec::new();
    if s.skipped > 0 {
        notes.push(format!("{} could not be read.", folders(s.skipped)));
    }
    if s.unwatched > 0 {
        let are = if s.unwatched == 1 { "is" } else { "are" };
        notes.push(format!(
            "{} {are} checked for changes every 5 minutes.",
            folders(s.unwatched)
        ));
    }
    if let Some(old) = replaces_text(s, sources) {
        notes.push(format!("Takes the place of {old} when it is indexed."));
    }
    notes
}

/// The line once a source has taken the place of others, from the status
/// before and the one after.
fn replaced_text(before: &[SourceStatus], after: &[SourceStatus]) -> Option<String> {
    before.iter().find_map(|new| {
        let done = after.iter().any(|s| {
            s.volume == new.volume && s.replaces.is_empty() && s.state == SourceState::Online
        });
        // One the new source does not reach stays beside it.
        let gone = |s: &&SourceStatus| !after.iter().any(|a| a.volume == s.volume);
        let gone: Vec<SourceStatus> = before.iter().filter(gone).cloned().collect();
        let old = replaces_text(new, &gone).filter(|_| done)?;
        Some(format!(
            "{} is indexed and took the place of {old}.",
            new.root
        ))
    })
}

/// How a source's state reads in Settings > Indexing.
pub fn source_state(s: &SourceStatus) -> (State, String) {
    let away = match s.state {
        SourceState::Online => return (State::Fine, "Up to date".into()),
        SourceState::Updating if s.found > 0 => {
            return (State::Fine, format!("Indexing, {} found", count(s.found)));
        }
        SourceState::Updating => return (State::Fine, "Indexing".into()),
        SourceState::Offline { .. } if s.waiting_for_owner => {
            format!("Waiting for {} to sign in", s.owner)
        }
        SourceState::Offline { .. } if s.sign_in_needed => "Sign-in needed".into(),
        SourceState::Offline { .. } if s.network => "Not reachable".into(),
        SourceState::Offline { .. } if s.folder => "Not available".into(),
        SourceState::Offline { .. } => "Not connected".into(),
    };
    (State::Warning, away)
}

/// What a dropdown with these chosen shows: none, the only one cut to `max`
/// characters, or how many.
pub fn chosen_text(chosen: &[&str], what: &str, max: usize) -> String {
    match chosen {
        [] => "None".into(),
        [one] => cut_middle(one, max),
        more => format!("{} {what}", more.len()),
    }
}

/// `text` with its middle left out when it is longer than `max` characters.
pub fn cut_middle(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let kept = max.saturating_sub(1);
    let end = kept / 2;
    let start: String = text.chars().take(kept - end).collect();
    let end: String = text.chars().skip(count - end).collect();
    format!("{start}…{end}")
}

/// The rescan intervals offered for a network source (Linux), in minutes.
pub const RESCAN_CHOICES: [u32; 9] = [5, 10, 15, 30, 60, 120, 240, 720, 1440];

/// A rescan interval as shown: "15 minutes", "1 hour", "24 hours".
pub fn minutes_text(m: u32) -> String {
    match m {
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        1 => "1 minute".into(),
        m => format!("{m} minutes"),
    }
}

/// Settings > Indexing > Storage: what is kept on disk, each line's name
/// and text.
pub fn storage(status: &Status) -> [(&'static str, String); 3] {
    let entries = entries_searched(&status.sources);
    let index = match status.index_bytes {
        0 => "Not saved yet".to_owned(),
        bytes => format!(
            "{}, {}",
            format::size(bytes),
            format::plural(entries, "file or folder", "files and folders")
        ),
    };
    let stored = status.images.stored_bytes;
    let text = match (stored, status.images.stored_any) {
        (0, _) => "None".to_owned(),
        (_, true) => format!("{}, encrypted", format::size(stored)),
        (_, false) => format!(
            "None. The empty file for it takes {}.",
            format::size(stored)
        ),
    };
    let total = format::size(status.index_bytes.saturating_add(stored));
    [
        ("Index", index),
        ("Text indexed by plugins", text),
        ("Total", total),
    ]
}

/// The least that should be free on the drive of the index.
const LEAST_FREE: u64 = 1 << 30;

/// Told while the drive of the index has too little room for its next save
/// and the text still to be read.
pub fn low_space(status: &Status) -> Option<String> {
    let space = status.space?;
    let needed = space.needed.max(LEAST_FREE);
    (space.free < needed).then(|| {
        format!(
            "The drive with the index has {} free. CenterSearch needs {} there to go on saving the index and the text read from your files. Free up space on it.",
            format::size(space.free),
            format::size(needed)
        )
    })
}

/// Shown once below the sources when any of them has folders past the
/// system's watch limits (Linux).
pub fn watch_limit_hint(status: &Status) -> Option<&'static str> {
    status.sources.iter().any(|s| s.unwatched > 0).then_some(
        "The system's limit on watched folders is reached, so changes in some folders are found only every 5 minutes. To have all changes found at once, raise fs.inotify.max_user_watches and fs.fanotify.max_user_marks.",
    )
}

#[cfg(test)]
mod tests {
    use core_protocol::message::{MAX_SHORTCUTS, Results, Timestamp};

    use super::*;

    fn connected() -> Model {
        let mut m = Model::new();
        m.on_event(Event::Connected);
        m.take_outbox();
        m
    }

    #[test]
    fn a_source_says_what_it_is() {
        let mut s = source(SourceState::Online, 0);
        (s.folder, s.network, s.by_switch) = (false, false, false);
        assert_eq!(source_kind(&s), "Drive");
        s.by_switch = true;
        assert_eq!(source_kind(&s), "Drive, added automatically");
        (s.folder, s.by_switch) = (true, false);
        assert_eq!(source_kind(&s), "Folder");
        s.network = true;
        assert_eq!(source_kind(&s), "Network folder");
    }

    #[test]
    fn drives_are_listed_first_then_folders_then_network_folders() {
        let listed = [
            (1, true, true),
            (2, true, false),
            (3, false, false),
            (4, true, true),
            (5, true, false),
            (6, false, false),
        ];
        let sources = listed.map(|(volume, folder, network)| SourceStatus {
            volume,
            folder,
            network,
            ..source(SourceState::Online, 0)
        });
        let order: Vec<_> = sources_grouped(&sources).iter().map(|s| s.volume).collect();
        assert_eq!(order, [3, 6, 2, 5, 1, 4]);
    }

    fn source(state: SourceState, found: u64) -> SourceStatus {
        SourceStatus {
            volume: 1,
            label: "Data".into(),
            root: r"E:\".into(),
            kind: "NTFS".into(),
            state,
            entries: 10,
            memory_bytes: 0,
            skipped: 0,
            unwatched: 0,
            forget_after_days: None,
            folder: false,
            by_switch: false,
            ignore_list: Some(true),
            found,
            network: false,
            owner: String::new(),
            rescan_minutes: 0,
            waiting_for_owner: false,
            sign_in_needed: false,
            replaces: Vec::new(),
            folders_top: r"E:\".into(),
            excluded: Vec::new(),
            without_plugins: Vec::new(),
        }
    }

    #[test]
    fn what_a_location_leaves_out_is_sent_whole() {
        let mut m = Model::new();
        m.on_event(Event::Connected);
        let mut one = source(SourceState::Online, 0);
        one.excluded = vec![r"Work\old".into()];
        one.without_plugins = vec!["gone".into()];
        m.on_event(Event::Reply(ServiceReply::Status(status(vec![one], true))));
        m.take_outbox();

        m.add_excluded(1, vec![r"E:\raw".into(), r"E:\b".into()]);
        m.remove_excluded(1, r"Work\old");
        m.set_without_plugin(1, "ocr", true);
        m.set_without_plugin(1, "ocr", false);
        let out = m.take_outbox();
        let folders = |r: &TrayRequest| match r {
            TrayRequest::SetExcluded {
                volume: 1, folders, ..
            } => folders.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(folders(&out[0]), [r"Work\old", "raw", "b"]);
        assert_eq!(folders(&out[1]), ["raw", "b"]);
        let plugins = |r: &TrayRequest| match r {
            TrayRequest::SetWithoutPlugins {
                volume: 1, plugins, ..
            } => plugins.clone(),
            other => panic!("{other:?}"),
        };
        assert_eq!(plugins(&out[2]), ["gone", "ocr"], "one not installed stays");
        assert_eq!(plugins(&out[3]), ["gone"]);

        // As many as a location can have, and one that is there already.
        let new = |n: usize| (0..n).map(|n| format!(r"E:\{n}")).collect::<Vec<_>>();
        m.add_excluded(1, new(MAX_EXCLUDED - 1));
        assert!(m.take_outbox().is_empty());
        assert_eq!(
            m.message.as_deref(),
            Some(
                "At most 256 folders can be excluded from E:\\. Remove some, or exclude the \
                 folder that holds them."
            )
        );
        let mut fits = new(MAX_EXCLUDED - 2);
        fits.push(r"E:\raw".into());
        m.add_excluded(1, fits);
        assert_eq!(folders(&m.take_outbox()[0]).len(), MAX_EXCLUDED);
        assert_eq!(m.message, None);
    }

    #[test]
    fn a_status_from_before_a_change_does_not_undo_it() {
        let mut m = Model::new();
        m.on_event(Event::Connected);
        let mut before = source(SourceState::Online, 0);
        before.excluded = vec!["c".into()];
        let told = |m: &mut Model, id, source: &SourceStatus| {
            let mut s = status(vec![source.clone()], true);
            s.id = id;
            m.on_event(Event::Reply(ServiceReply::Status(s)));
        };
        told(&mut m, 1, &before);
        m.add_excluded(1, vec![r"E:\a".into()]);
        m.set_without_plugin(1, "ocr", true);
        told(&mut m, 1, &before);
        let now = |m: &Model| {
            let s = &m.status.as_ref().unwrap().sources[0];
            (s.excluded.clone(), s.without_plugins.clone())
        };
        assert_eq!(now(&m), (vec!["c".into(), "a".into()], vec!["ocr".into()]));
        // One from after it says how it is.
        told(&mut m, 100, &before);
        assert_eq!(now(&m), (vec!["c".into()], vec![]));
    }

    #[test]
    fn a_dropdown_shows_none_one_or_how_many() {
        assert_eq!(chosen_text(&[], "folders", 36), "None");
        assert_eq!(chosen_text(&["Work"], "folders", 36), "Work");
        assert_eq!(chosen_text(&["a", "b"], "folders", 36), "2 folders");
        assert_eq!(cut_middle("abcdefghij", 10), "abcdefghij");
        assert_eq!(cut_middle("abcdefghijk", 10), "abcde…hijk");
        assert_eq!(cut_middle("čćžšđčćžšđč", 4), "čć…č");
    }

    fn status(sources: Vec<SourceStatus>, answered: bool) -> Status {
        Status {
            id: 0,
            version: "0".into(),
            index_folder: String::new(),
            settings_folder: String::new(),
            administrator_rights: false,
            logs_folder: String::new(),
            sources,
            fixed_drives: false,
            add_new_fixed_drives: true,
            first_start_answered: answered,
            plugins: Vec::new(),
            peers: Default::default(),
            images: Default::default(),
            index_bytes: 0,
            space: None,
            keeps_sign_in: false,
        }
    }

    fn row(name: &str) -> ResultRow {
        ResultRow {
            name: name.into(),
            folder: r"E:\".into(),
            size: 1,
            modified: Timestamp(0),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: core_protocol::message::RowOpen::Own,
            line: None,
        }
    }

    fn query_id(out: &[TrayRequest]) -> RequestId {
        out.iter()
            .find_map(|r| match r {
                TrayRequest::Query(q) => Some(q.id),
                _ => None,
            })
            .expect("a search was sent")
    }

    fn plugin_results(query: RequestId, name: &str, first: u32, rows: &[&str]) -> ServiceReply {
        ServiceReply::Results(Results {
            query,
            source: Source::Plugin { name: name.into() },
            total: u64::from(first) + rows.len() as u64,
            first_row: first,
            lines: false,
            text_comes: false,
            rows: rows.iter().map(|r| row(r)).collect(),
        })
    }

    #[test]
    fn a_paired_machines_rows_are_in_a_table_of_their_own() {
        let mut m = with_laptop(true, true);
        m.search("title");
        let sent = m.take_outbox();
        let (q, peers) = (query_id(&sent), asked_peers(&sent).unwrap().id);
        assert_ne!(q, peers);
        // A plugin of the same name is something else.
        m.on_event(Event::Reply(plugin_results(q, "laptop", 0, &["p"])));
        m.on_event(Event::Reply(from_laptop(peers, 950, &["a.txt", "b.txt"])));
        m.peers.settle();
        assert_eq!(m.total, 0, "not among this machine's rows");
        assert_eq!(m.plugin_parts().len(), 1);
        assert_eq!(m.peers.len(), 2);
        // The count is the other machine's, not the number of rows sent.
        let title = "Paired computers: Showing 2 of 950 matches";
        assert_eq!(m.peers.title(), title);
        // Each search ends by itself.
        m.on_event(Event::Reply(ServiceReply::AllDone { query: peers }));
        assert!(!m.answered());
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q }));
        assert!(m.answered());
    }

    fn with_laptop(on: bool, online: bool) -> Model {
        let mut m = connected();
        m.on_event(Event::Reply(laptop_status(on, online)));
        m.take_outbox();
        m
    }

    fn laptop_status(on: bool, online: bool) -> ServiceReply {
        let mut s = status(Vec::new(), true);
        s.peers.on = on;
        s.peers.machines = vec![MachineStatus {
            name: "laptop".into(),
            paired: true,
            state: if online {
                MachineState::Connected
            } else {
                MachineState::Offline
            },
            on: true,
            text: false,
            files: false,
        }];
        ServiceReply::Status(s)
    }

    fn from_laptop(query: RequestId, total: u64, rows: &[&str]) -> ServiceReply {
        ServiceReply::Results(Results {
            query,
            source: Source::Peer {
                machine: "laptop".into(),
            },
            total,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: rows.iter().map(|r| row(r)).collect(),
        })
    }

    fn asked_peers(out: &[TrayRequest]) -> Option<Query> {
        out.iter().find_map(|r| match r {
            TrayRequest::AskPeers(q) => Some(q.clone()),
            _ => None,
        })
    }

    #[test]
    fn each_table_has_a_sort_of_its_own() {
        let mut m = with_laptop(true, true);
        m.search("title");
        let first = asked_peers(&m.take_outbox()).unwrap();
        assert_eq!(first.sort.key, SortKey::Relevance);
        // The local list's sort asks no paired computer.
        m.set_sort(Sort {
            key: SortKey::Size,
            descending: true,
        });
        assert!(asked_peers(&m.take_outbox()).is_none());
        // The other one's asks the paired computers only.
        m.sort_peers(By::Rows(SortKey::Modified), true);
        let sent = m.take_outbox();
        assert!(matches!(sent[0], TrayRequest::Cancel { query } if query == first.id));
        assert!(!sent.iter().any(|r| matches!(r, TrayRequest::Query(_))));
        let second = asked_peers(&sent).unwrap();
        assert_eq!(second.text, "title");
        assert_eq!(
            (second.sort.key, second.sort.descending),
            (SortKey::Modified, true)
        );
        assert_eq!(m.sort().key, SortKey::Size);
        // By computer: nobody is asked.
        m.sort_peers(By::Computer, false);
        assert!(m.take_outbox().is_empty());
        // The answer to the first question comes too late.
        m.on_event(Event::Reply(from_laptop(first.id, 1, &["old"])));
        m.on_event(Event::Reply(from_laptop(second.id, 1, &["new"])));
        m.peers.settle();
        assert_eq!(m.peers.get(0).unwrap().1.name, "new");
    }

    #[test]
    fn paired_computers_are_asked_while_sharing_is_on_and_shown_while_there() {
        let mut m = with_laptop(false, true);
        m.search("title");
        assert!(asked_peers(&m.take_outbox()).is_none());
        // Turned on while a search is shown.
        m.on_event(Event::Reply(laptop_status(true, true)));
        let q = asked_peers(&m.take_outbox()).unwrap();
        m.on_event(Event::Reply(from_laptop(q.id, 1, &["a"])));
        m.peers.settle();
        assert_eq!(m.peers.len(), 1);
        m.on_event(Event::Reply(laptop_status(true, true)));
        assert!(asked_peers(&m.take_outbox()).is_none(), "asked already");
        // It went off.
        m.on_event(Event::Reply(laptop_status(true, false)));
        m.peers.settle();
        assert!(m.peers.is_empty());
        // The box was emptied.
        m.on_event(Event::Reply(from_laptop(q.id, 1, &["a"])));
        m.search("");
        assert!(m.peers.is_empty());
        assert!(asked_peers(&m.take_outbox()).is_none());
    }

    #[test]
    fn the_machines_settings_send_their_requests_and_name_each_state() {
        let mut m = connected();
        m.on_event(Event::Reply(ServiceReply::Status(status(Vec::new(), true))));
        m.take_outbox();
        m.set_peers_on(true);
        m.set_machine_on("laptop", false);
        m.unpair("laptop");
        m.send_text_key("laptop", "secret", "");
        let sent = m.take_outbox();
        assert!(matches!(
            &sent[3],
            TrayRequest::SendTextKey { machine, password, key_file, .. }
                if machine == "laptop" && password.0 == "secret" && key_file.is_empty()
        ));
        let sent = &sent[..3];
        assert!(matches!(sent[0], TrayRequest::SetPeersOn { on: true, .. }));
        assert!(matches!(
            &sent[1],
            TrayRequest::SetMachineOn { machine, on: false, .. } if machine == "laptop"
        ));
        assert!(matches!(
            &sent[2],
            TrayRequest::Unpair { machine, .. } if machine == "laptop"
        ));
        assert_eq!(sent.len(), 3);
        m.set_machine_files("laptop", true);
        assert!(matches!(
            &m.take_outbox()[..],
            [TrayRequest::SetMachineFiles { machine, on: true, .. }] if machine == "laptop"
        ));
        // Shown at once; the next status confirms it.
        assert!(m.status.as_ref().unwrap().peers.on);
    }

    #[test]
    fn only_a_connected_computer_has_no_explanation() {
        use MachineState as S;
        assert_eq!(machine_state(S::Connected), (State::Fine, "Connected"));
        assert_eq!(machine_state_why(S::Connected), None);
        for (state, text) in [
            (S::Offline, "Offline"),
            (S::Unpaired, "Unpaired"),
            (S::NotAnswering, "Not answering"),
            (S::PairAgain, "Pair again"),
            (S::OtherVersion, "Different version"),
        ] {
            assert_eq!(machine_state(state), (State::Warning, text));
            assert!(machine_state_why(state).is_some(), "{text}");
        }
    }

    #[test]
    fn pairing_sends_its_requests_and_keeps_its_answer_apart() {
        let mut m = connected();
        m.on_event(Event::Reply(ServiceReply::Status(status(Vec::new(), true))));
        m.take_outbox();
        m.show_pairing_code();
        m.pair_with("laptop", "1234-5678");
        let sent = m.take_outbox();
        assert!(matches!(sent[0], TrayRequest::ShowPairingCode { .. }));
        let TrayRequest::PairWith { id, machine, code } = &sent[1] else {
            panic!("{sent:?}");
        };
        assert_eq!((machine.as_str(), code.as_str()), ("laptop", "1234-5678"));
        assert!(m.pairing_waits());

        // Its refusal is pairing's own message, not the settings' one.
        m.on_event(Event::Reply(ServiceReply::Refused {
            id: *id,
            message: "The code did not match.".into(),
        }));
        assert_eq!(m.pair_message.as_deref(), Some("The code did not match."));
        assert_eq!(m.message, None);
        assert!(!m.pairing_waits());

        // The next attempt clears it; done leaves none.
        m.take_outbox();
        m.pair_with("laptop", "8765-4321");
        assert_eq!(m.pair_message, None);
        let sent = m.take_outbox();
        let TrayRequest::PairWith { id, .. } = &sent[0] else {
            panic!("{sent:?}");
        };
        m.on_event(Event::Reply(ServiceReply::Done { id: *id }));
        assert_eq!(m.pair_message, None);
        assert!(!m.pairing_waits());

        // An empty code is not sent.
        m.take_outbox();
        m.pair_with("laptop", "  ");
        assert!(m.take_outbox().is_empty());

        // Nor one longer than the service takes.
        m.pair_with("laptop", &"é".repeat(17));
        assert!(m.take_outbox().is_empty());
        assert!(!m.pairing_waits());
        assert!(m.pair_message.is_some());

        // A connection lost before the answer ends the wait, with a word.
        m.pair_with("laptop", "1234-5678");
        assert!(m.pairing_waits());
        m.on_event(Event::NotConnected("not running".into()));
        assert!(!m.pairing_waits());
        assert_eq!(m.pair_message.as_deref(), Some(NO_PAIR_ANSWER));
        // Not connected, nothing is sent and nothing waits.
        m.take_outbox();
        m.pair_with("laptop", "1234-5678");
        assert!(m.take_outbox().is_empty());
        assert!(!m.pairing_waits());
        // The same when the service is there again before an answer came.
        m.on_event(Event::Connected);
        m.take_outbox();
        m.pair_with("laptop", "1234-5678");
        m.on_event(Event::Connected);
        assert!(!m.pairing_waits());
        assert_eq!(m.pair_message.as_deref(), Some(NO_PAIR_ANSWER));

        assert_eq!(code_time_text(119), "1:59");
        assert_eq!(code_time_text(5), "0:05");
    }

    #[test]
    fn a_remote_rows_full_path_uses_the_other_machines_separator() {
        let at = |folder: &str| ResultRow {
            folder: folder.into(),
            ..row("a.txt")
        };
        assert_eq!(full_path(&at(r"C:\data")), r"C:\data\a.txt");
        assert_eq!(full_path(&at(r"C:\")), r"C:\a.txt");
        assert_eq!(full_path(&at("/home/x")), "/home/x/a.txt");
        assert_eq!(full_path(&at("/")), "/a.txt");
        assert_eq!(full_path(&at("")), "a.txt");
    }

    #[test]
    fn plugin_rows_are_kept_under_their_plugin_apart_from_the_name_rows() {
        let mut m = connected();
        m.search("title");
        let q = query_id(&m.take_outbox());
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q,
            source: Source::Local,
            total: 1,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: vec![row("title.txt")],
        })));
        m.on_event(Event::Reply(plugin_results(q, "Bookmarks", 0, &["a", "b"])));
        m.on_event(Event::Reply(plugin_results(q, "Mail", 0, &["c"])));
        m.on_event(Event::Reply(plugin_results(q, "Bookmarks", 2, &["d"])));
        m.on_event(Event::Reply(ServiceReply::SourceDone {
            query: q,
            source: Source::Plugin {
                name: "Bookmarks".into(),
            },
        }));
        // Rows of another search are not shown.
        m.on_event(Event::Reply(plugin_results(q + 100, "Mail", 1, &["x"])));
        assert_eq!(m.total, 1);
        assert_eq!(m.row(0).unwrap().name, "title.txt");
        let parts: Vec<(&str, Vec<&str>, bool)> = m
            .plugin_parts()
            .iter()
            .map(|p| {
                (
                    p.name.as_str(),
                    p.rows.iter().map(|r| r.name.as_str()).collect(),
                    p.done,
                )
            })
            .collect();
        assert_eq!(
            parts,
            vec![
                ("Bookmarks", vec!["a", "b", "d"], true),
                ("Mail", vec!["c"], false)
            ]
        );
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q }));
        assert!(m.plugin_parts().iter().all(|p| p.done));

        // Another order of the same text keeps them (the service does not
        // ask the plugins again); a plugin's first rows replace its own.
        m.set_sort(Sort {
            key: SortKey::Name,
            descending: false,
        });
        let q2 = query_id(&m.take_outbox());
        assert_eq!(m.plugin_parts().len(), 2);
        m.on_event(Event::Reply(plugin_results(q2, "Mail", 0, &["e"])));
        let mail: Vec<&str> = m.plugin_parts()[1]
            .rows
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(mail, vec!["e"]);
        assert_eq!(m.plugin_parts()[0].rows.len(), 3);

        // A new search starts without them.
        m.search("other");
        assert!(m.plugin_parts().is_empty());
    }

    #[test]
    fn plugin_requests_and_texts() {
        let mut m = connected();
        m.set_plugin_on("bookmarks", true);
        m.set_plugin_setting("bookmarks", "limit", SettingValue::Int(20));
        let out = m.take_outbox();
        assert!(
            matches!(&out[0], TrayRequest::SetPluginOn { plugin, on: true, .. } if plugin == "bookmarks")
        );
        assert!(matches!(
            &out[1],
            TrayRequest::SetPluginSetting { plugin, setting, .. }
                if plugin == "bookmarks" && setting.key == "limit" && setting.value == SettingValue::Int(20)
        ));
        assert_eq!(out.len(), 2);

        m.on_event(Event::Reply(ServiceReply::Notice(Notice::WorkerDisabled {
            worker: "Bookmarks".into(),
            reason: "It stopped 3 times.".into(),
        })));
        assert_eq!(
            m.notice.as_deref(),
            Some("The plugin Bookmarks was disabled. It stopped 3 times.")
        );
    }

    #[test]
    fn asks_for_status_on_connect_and_then_every_second() {
        let mut m = Model::new();
        m.tick(Instant::now());
        assert!(
            m.take_outbox().is_empty(),
            "nothing is sent before connecting"
        );
        m.on_event(Event::Connected);
        let out = m.take_outbox();
        assert!(matches!(out[..], [TrayRequest::Status { .. }]));
        // Not again while that one is unanswered.
        m.tick(Instant::now());
        assert!(m.take_outbox().is_empty());
        let TrayRequest::Status { id } = out[0] else {
            unreachable!()
        };
        let mut s = status(Vec::new(), true);
        s.id = id;
        m.on_event(Event::Reply(ServiceReply::Status(s)));
        m.tick(Instant::now());
        assert!(m.take_outbox().is_empty(), "not before a second has passed");
        m.tick(Instant::now() + STATUS_EVERY);
        assert!(matches!(m.take_outbox()[..], [TrayRequest::Status { .. }]));
    }

    #[test]
    fn progress_line() {
        let mut m = Model::new();
        m.on_event(Event::NotConnected("not running".into()));
        assert_eq!(m.progress_line(), "not running");
        m.on_event(Event::Connected);
        m.on_event(Event::Reply(ServiceReply::Status(status(Vec::new(), true))));
        assert_eq!(
            m.progress_line(),
            "Nothing is indexed yet. Add a drive or a folder in Settings > Indexing."
        );
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Updating, 12_345)],
            true,
        ))));
        assert_eq!(
            m.progress_line(),
            r"Indexing E:\: 12,345 files and folders found so far."
        );
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Online, 0)],
            true,
        ))));
        assert_eq!(
            m.progress_line(),
            "10 files and folders indexed in 1 location."
        );
    }

    #[test]
    fn a_drive_away_for_long_is_told_with_what_happens() {
        let mut m = connected();
        let told = Notice::DriveForgetSoon {
            volume: 1,
            label: "Data".into(),
            days: 7,
        };
        m.on_event(Event::Reply(ServiceReply::Notice(told)));
        assert_eq!(
            m.notice.as_deref(),
            Some(
                "The drive Data is not connected. Its files are removed from the index in \
                 7 days unless it is connected before."
            )
        );
    }

    /// An action on rows not yet loaded: their chunks are asked for once,
    /// and the rows come back when all have arrived.
    #[test]
    fn gathering_rows_asks_for_what_is_missing() {
        let mut m = connected();
        let first = std::slice::from_ref(&(0..1));
        assert_eq!(m.gather(first), Gathered::Gone, "no search shown");
        m.search("alpha");
        let q = query_id(&m.take_outbox());
        let chunk = |first: u32, n: u32| {
            Event::Reply(ServiceReply::Results(Results {
                query: q,
                source: Source::Local,
                total: u64::from(3 * CHUNK),
                first_row: first,
                lines: false,
                text_comes: false,
                rows: (first..first + n).map(|i| row(&i.to_string())).collect(),
            }))
        };
        m.on_event(chunk(0, CHUNK));
        let places = [1..3, CHUNK * 2 + 5..CHUNK * 2 + 7];
        assert_eq!(m.gather(&places), Gathered::Waiting);
        let more = m.take_outbox();
        assert_eq!(
            more,
            vec![TrayRequest::MoreRows {
                query: q,
                rows: RowRange {
                    start: CHUNK * 2,
                    end: CHUNK * 3
                }
            }]
        );
        assert_eq!(m.gather(&places), Gathered::Waiting);
        assert!(m.take_outbox().is_empty(), "asked once");
        m.on_event(chunk(CHUNK * 2, CHUNK));
        let Gathered::All(rows) = m.gather(&places) else {
            panic!("all rows are in");
        };
        let names: Vec<String> = rows.into_iter().map(|r| r.name).collect();
        let want: Vec<String> = [1, 2, CHUNK * 2 + 5, CHUNK * 2 + 6]
            .iter()
            .map(u32::to_string)
            .collect();
        assert_eq!(names, want);
    }

    /// A model showing a search of `total` rows, with the first chunk in.
    fn with_rows(total: u32) -> (Model, impl Fn(u32, u32) -> Event) {
        let mut m = connected();
        m.search("alpha");
        let q = query_id(&m.take_outbox());
        let answer = move |first: u32, total: u32| {
            let end = (first + CHUNK).min(total);
            Event::Reply(ServiceReply::Results(Results {
                query: q,
                source: Source::Local,
                total: u64::from(total),
                first_row: first,
                lines: false,
                text_comes: false,
                rows: (first..end).map(|i| row(&i.to_string())).collect(),
            }))
        };
        m.on_event(answer(0, total));
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q }));
        (m, answer)
    }

    #[test]
    fn many_rows_are_gathered_a_few_at_a_time() {
        let total = CHUNK * 20;
        let (mut m, answer) = with_rows(total);
        let range = 0..total;
        let all = std::slice::from_ref(&range);
        let mut asked = 0;
        for _ in 0..40 {
            if let Gathered::All(rows) = m.gather(all) {
                assert_eq!(rows.len(), total as usize);
                assert_eq!(asked, 19);
                return;
            }
            let more = m.take_outbox();
            assert!(more.len() <= GATHER, "{} at once", more.len());
            for r in more {
                let TrayRequest::MoreRows { rows, .. } = r else {
                    panic!("only rows are asked for: {r:?}");
                };
                asked += 1;
                m.on_event(answer(rows.start, total));
            }
        }
        panic!("the rows never came together");
    }

    #[test]
    fn gathering_ends_when_the_list_got_shorter() {
        let (mut m, answer) = with_rows(CHUNK * 2);
        let range = CHUNK..CHUNK * 2;
        let places = std::slice::from_ref(&range);
        assert_eq!(m.gather(places), Gathered::Waiting);
        m.on_event(answer(CHUNK, CHUNK + 3));
        assert_eq!(m.gather(places), Gathered::Gone);
    }

    #[test]
    fn a_refresh_waits_while_the_rows_are_worked_with() {
        let (mut m, _) = with_rows(3);
        m.take_outbox();
        m.refresh_now = true;
        m.hold(true);
        m.maybe_refresh();
        assert!(m.take_outbox().is_empty());
        m.hold(false);
        m.maybe_refresh();
        assert!(
            m.take_outbox()
                .iter()
                .any(|r| matches!(r, TrayRequest::Query(_)))
        );
    }

    #[test]
    fn only_a_row_with_a_matching_line_has_room_for_it() {
        let mut m = connected();
        m.search("recu");
        let q = query_id(&m.take_outbox());
        let mut found = row("scan.png");
        found.line = Some(core_protocol::message::MatchLine {
            text: "Reçu no. 2048".into(),
            bold: vec![(0, 5)],
        });
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q,
            source: Source::Local,
            total: 2,
            first_row: 0,
            lines: true,
            text_comes: false,
            rows: vec![row("recu.txt"), found.clone()],
        })));
        assert_eq!(m.places(20.0, 18.0).height(0), 20.0);
        assert_eq!(m.places(20.0, 18.0).height(1), 38.0);
        assert_eq!(m.row(1).unwrap().line, found.line);
        assert!(m.row(0).unwrap().line.is_none());
        // The same search again: rows that have not come yet keep their
        // height.
        m.refresh_now = true;
        m.done = true;
        m.maybe_refresh();
        let q = query_id(&m.take_outbox());
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q,
            source: Source::Local,
            total: 2,
            first_row: 0,
            lines: true,
            text_comes: false,
            rows: vec![row("recu.txt")],
        })));
        assert_eq!(m.places(20.0, 18.0).height(1), 38.0);
        // The next search starts without.
        m.search("other");
        let q = query_id(&m.take_outbox());
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q,
            source: Source::Local,
            total: 2,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: vec![row("other"), row("another")],
        })));
        assert_eq!(m.places(20.0, 18.0).height(1), 20.0);
    }

    #[test]
    fn a_search_that_cannot_be_read_names_the_word() {
        let mut m = connected();
        let mut said = |word: &str, message: &str| {
            m.search(&format!("{word} x"));
            let query = query_id(&m.take_outbox());
            m.on_event(Event::Reply(ServiceReply::QueryError {
                query,
                word: word.into(),
                message: message.into(),
            }));
            m.query_error.clone().unwrap()
        };
        assert_eq!(
            said("size:lots", "a size is a number with a unit, such as 10mb"),
            "\"size:lots\" cannot be read: a size is a number with a unit, such as 10mb."
        );
        assert_eq!(
            said("ext:", "ext: needs an extension, such as ext:pdf"),
            "ext: needs an extension, such as ext:pdf."
        );
        assert_eq!(
            said("", "The search was stopped."),
            "The search was stopped."
        );
    }

    #[test]
    fn search_cancels_the_last_one_and_fills_rows() {
        let mut m = connected();
        m.search("alpha");
        let out = m.take_outbox();
        let TrayRequest::Query(q) = &out[0] else {
            panic!("{out:?}")
        };
        assert_eq!(
            q.rows,
            RowRange {
                start: 0,
                end: CHUNK
            }
        );
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q.id,
            source: Source::Local,
            total: 1000,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: vec![row("a"), row("b")],
        })));
        assert_eq!(m.total, 1000);
        assert_eq!(m.row(1).unwrap().name, "b");
        assert!(m.row(2).is_none());

        // Scrolling to rows 390 to 420 asks for the chunks from 200 and 400.
        m.show_rows(390, 420);
        let more = m.take_outbox();
        assert_eq!(
            more,
            vec![
                TrayRequest::MoreRows {
                    query: q.id,
                    rows: RowRange {
                        start: 200,
                        end: 400
                    }
                },
                TrayRequest::MoreRows {
                    query: q.id,
                    rows: RowRange {
                        start: 400,
                        end: 600
                    }
                },
            ]
        );
        m.show_rows(390, 420);
        assert!(m.take_outbox().is_empty(), "each chunk is asked for once");

        // Answers to an older search are not shown.
        m.search("beta");
        let out = m.take_outbox();
        assert_eq!(out[0], TrayRequest::Cancel { query: q.id });
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q.id,
            source: Source::Local,
            total: 5,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: vec![row("old")],
        })));
        assert_eq!(m.total, 0);
        assert!(m.row(0).is_none());

        m.search("  ");
        assert_eq!(m.take_outbox().len(), 1, "an empty box only cancels");
        assert!(!m.searching());
    }

    /// The search sent again when a scan finishes keeps the rows shown
    /// until its answer arrives, so the list does not go blank.
    #[test]
    fn refresh_keeps_rows_until_answered() {
        let mut m = connected();
        let answer = |m: &mut Model, id, name: &str| {
            m.on_event(Event::Reply(ServiceReply::Results(Results {
                query: id,
                source: Source::Local,
                total: 1,
                first_row: 0,
                lines: false,
                text_comes: false,
                rows: vec![row(name)],
            })));
            m.on_event(Event::Reply(ServiceReply::AllDone { query: id }));
        };
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Updating, 5)],
            true,
        ))));
        m.search("a");
        let TrayRequest::Query(q) = m.take_outbox().remove(0) else {
            panic!()
        };
        answer(&mut m, q.id, "old");
        let generation = m.generation;

        // The scan finishes: the search is sent again, the old row stays.
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Online, 0)],
            true,
        ))));
        let out = m.take_outbox();
        assert_eq!(out[0], TrayRequest::Cancel { query: q.id });
        let TrayRequest::Query(again) = &out[1] else {
            panic!("{out:?}")
        };
        assert_eq!(m.row(0).unwrap().name, "old");
        assert_eq!(m.total, 1);
        assert!(!m.answered());
        assert_eq!(m.generation, generation);

        answer(&mut m, again.id, "new");
        assert_eq!(m.row(0).unwrap().name, "new");
        assert!(m.answered());
        assert_ne!(m.generation, generation, "the window drops its selection");
        assert_eq!(m.row_of(&file_of(&row("new"))), Some(0));
        assert_eq!(m.row_of(&file_of(&row("old"))), None);

        // The same status again: nothing is sent.
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Online, 0)],
            true,
        ))));
        assert!(m.take_outbox().is_empty());
    }

    /// A source going offline or coming back changes what the search finds
    /// (offline paths are left out unless ticked): the search is sent again
    /// at once, though no entry count changed.
    #[test]
    fn a_source_going_offline_or_back_sends_the_search_again() {
        let mut m = connected();
        let online = || status(vec![source(SourceState::Online, 0)], true);
        let offline = || {
            status(
                vec![source(
                    SourceState::Offline {
                        last_seen: Timestamp(5),
                    },
                    0,
                )],
                true,
            )
        };
        m.on_event(Event::Reply(ServiceReply::Status(online())));
        m.search("a");
        let q = query_id(&m.take_outbox());
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q }));
        m.on_event(Event::Reply(ServiceReply::Status(offline())));
        let q2 = query_id(&m.take_outbox());
        assert_ne!(q2, q);
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q2 }));
        m.on_event(Event::Reply(ServiceReply::Status(online())));
        assert_ne!(query_id(&m.take_outbox()), q2);
    }

    /// A scan that finishes while the search is still running: the refresh
    /// waits for the search to finish, and is then sent, not dropped.
    #[test]
    fn refresh_waits_for_the_running_search() {
        let mut m = connected();
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Updating, 5)],
            true,
        ))));
        m.search("a");
        let TrayRequest::Query(q) = m.take_outbox().remove(0) else {
            panic!()
        };
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![source(SourceState::Online, 0)],
            true,
        ))));
        m.tick(Instant::now());
        assert!(
            !m.take_outbox()
                .iter()
                .any(|r| matches!(r, TrayRequest::Query(_))),
            "not while the search runs"
        );
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q.id }));
        let out = m.take_outbox();
        assert!(
            out.iter().any(|r| matches!(r, TrayRequest::Query(_))),
            "sent once it finished: {out:?}"
        );
    }

    /// Settings has no search box; going there and back keeps the search
    /// text and its rows, and sends no new search.
    #[test]
    fn settings_and_back_keep_the_search() {
        let mut m = connected();
        m.search("alpha");
        let TrayRequest::Query(q) = m.take_outbox().remove(0) else {
            panic!()
        };
        m.on_event(Event::Reply(ServiceReply::Results(Results {
            query: q.id,
            source: Source::Local,
            total: 1,
            first_row: 0,
            lines: false,
            text_comes: false,
            rows: vec![row("a")],
        })));
        m.on_event(Event::Reply(ServiceReply::AllDone { query: q.id }));
        let generation = m.generation;
        assert!(!m.in_settings());
        m.show_settings(true);
        assert!(m.in_settings());
        m.show_settings(false);
        assert!(!m.in_settings());
        assert!(
            !m.take_outbox()
                .iter()
                .any(|r| matches!(r, TrayRequest::Query(_) | TrayRequest::Cancel { .. })),
            "no search is sent or cancelled"
        );
        assert_eq!(m.text, "alpha");
        assert_eq!(m.row(0).unwrap().name, "a");
        assert_eq!(m.generation, generation);
    }

    #[test]
    fn sorting_sends_the_search_again() {
        let mut m = connected();
        let by_size = Sort {
            key: SortKey::Size,
            descending: true,
        };
        // No search shown: only remembered.
        m.set_sort(by_size);
        assert!(m.take_outbox().is_empty());
        m.search("alpha");
        let TrayRequest::Query(q) = m.take_outbox().remove(0) else {
            panic!()
        };
        assert_eq!(q.sort, by_size);
        let generation = m.generation;
        let by_name = Sort {
            key: SortKey::Name,
            descending: false,
        };
        m.set_sort(by_name);
        let out = m.take_outbox();
        assert_eq!(out[0], TrayRequest::Cancel { query: q.id });
        let TrayRequest::Query(again) = &out[1] else {
            panic!("{out:?}")
        };
        assert_eq!(again.sort, by_name);
        assert_eq!(again.text, "alpha");
        assert_ne!(m.generation, generation, "the window drops its selection");
        m.set_sort(by_name);
        assert!(m.take_outbox().is_empty(), "the same order sends nothing");
    }

    #[test]
    fn first_start_question() {
        let mut m = connected();
        assert!(!m.ask_first_start(), "not before the status says so");
        m.on_event(Event::Reply(ServiceReply::Status(status(
            Vec::new(),
            false,
        ))));
        assert!(m.ask_first_start());
        m.answer_first_start(true);
        assert!(!m.ask_first_start());
        assert_eq!(
            m.take_outbox(),
            vec![TrayRequest::SetIndexing {
                id: m.next_id,
                fixed_drives: true,
                // Left as it was.
                add_new_fixed_drives: true,
            }]
        );
    }

    #[test]
    fn the_ignore_list_of_one_drive_is_sent_and_shown_at_once() {
        let mut m = connected();
        let one = source(SourceState::Online, 0);
        let two = SourceStatus {
            volume: 2,
            ..one.clone()
        };
        m.on_event(Event::Reply(ServiceReply::Status(status(
            vec![one, two],
            true,
        ))));
        m.set_ignore_list(2, false);
        let id = m.next_id;
        assert_eq!(
            m.take_outbox(),
            vec![TrayRequest::SetIgnoreList {
                id,
                volume: 2,
                on: false
            }]
        );
        let shown = &m.status.as_ref().unwrap().sources;
        assert_eq!(shown[0].ignore_list, Some(true));
        assert_eq!(shown[1].ignore_list, Some(false));
    }

    #[test]
    fn refusals_are_shown() {
        let mut m = connected();
        m.add_folder("relative".into());
        m.take_outbox();
        m.on_event(Event::Reply(ServiceReply::Refused {
            id: m.next_id,
            message: "A folder is given by its full path.".into(),
        }));
        assert_eq!(
            m.message.as_deref(),
            Some("A folder is given by its full path.")
        );
        assert!(matches!(m.take_outbox()[..], [TrayRequest::Status { .. }]));
        m.remove(1);
        assert!(m.message.is_none(), "a new action clears the message");
    }

    #[test]
    fn network_folder_requests() {
        let mut m = connected();
        m.add_network_folder("  ".into());
        assert!(m.take_outbox().is_empty(), "nothing sent for an empty path");
        assert_eq!(
            m.message.as_deref(),
            Some("Type the network folder's path first.")
        );
        m.add_network_folder(r" \\nas\photos ".into());
        assert!(m.message.is_none());
        assert_eq!(
            m.take_outbox(),
            vec![TrayRequest::AddNetworkFolder {
                id: m.next_id,
                path: r"\\nas\photos".into(),
                sign_in: None,
            }]
        );

        let mut s = source(SourceState::Online, 0);
        s.network = true;
        s.rescan_minutes = 15;
        m.on_event(Event::Reply(ServiceReply::Status(status(vec![s], true))));
        m.take_outbox();
        m.set_rescan_minutes(1, 2);
        assert_eq!(
            m.take_outbox(),
            vec![TrayRequest::SetRescanMinutes {
                id: m.next_id,
                volume: 1,
                minutes: 5,
            }],
            "kept within 5 to 1,440 minutes"
        );
        assert_eq!(m.status.as_ref().unwrap().sources[0].rescan_minutes, 5);
        m.set_rescan_minutes(1, 5_000);
        assert!(matches!(
            m.take_outbox()[..],
            [TrayRequest::SetRescanMinutes { minutes: 1440, .. }]
        ));
    }

    #[test]
    fn rescan_choices() {
        assert!(RESCAN_CHOICES.iter().all(|m| RESCAN_MINUTES.contains(m)));
        assert!(RESCAN_CHOICES.contains(&15), "the default is offered");
        assert_eq!(minutes_text(5), "5 minutes");
        assert_eq!(minutes_text(60), "1 hour");
        assert_eq!(minutes_text(1440), "24 hours");
    }

    #[test]
    fn state_texts() {
        let is = |s: &SourceStatus, state, text: &str| {
            assert_eq!(source_state(s), (state, text.to_owned()));
        };
        is(&source(SourceState::Online, 0), State::Fine, "Up to date");
        is(
            &source(SourceState::Updating, 2_000),
            State::Fine,
            "Indexing, 2,000 found",
        );
        let mut folder = source(
            SourceState::Offline {
                last_seen: Timestamp(0),
            },
            0,
        );
        is(&folder, State::Warning, "Not connected");
        folder.folder = true;
        is(&folder, State::Warning, "Not available");
        folder.network = true;
        folder.owner = "tester".into();
        is(&folder, State::Warning, "Not reachable");
        folder.sign_in_needed = true;
        is(&folder, State::Warning, "Sign-in needed");
        folder.waiting_for_owner = true;
        is(&folder, State::Warning, "Waiting for tester to sign in");

        let mut s = source(SourceState::Online, 0);
        assert!(source_notes(&s, &[]).is_empty());
        s.skipped = 1;
        assert_eq!(source_notes(&s, &[]), ["1 folder could not be read."]);
        s.skipped = 1_200;
        s.unwatched = 12_345;
        assert_eq!(
            source_notes(&s, &[]),
            [
                "1,200 folders could not be read.",
                "12,345 folders are checked for changes every 5 minutes."
            ]
        );
        s.skipped = 0;
        s.unwatched = 1;
        assert_eq!(
            source_notes(&s, &[]),
            ["1 folder is checked for changes every 5 minutes."]
        );
    }

    #[test]
    fn watch_limit_hint_once_any_source_has_unwatched_folders() {
        let mut status = status(
            vec![
                source(SourceState::Online, 0),
                source(SourceState::Online, 0),
            ],
            true,
        );
        assert_eq!(watch_limit_hint(&status), None);
        status.sources[1].unwatched = 7;
        assert_eq!(
            watch_limit_hint(&status),
            Some(
                "The system's limit on watched folders is reached, so changes in some folders are found only every 5 minutes. To have all changes found at once, raise fs.inotify.max_user_watches and fs.fanotify.max_user_marks."
            )
        );
    }

    fn sent_query(out: &[TrayRequest]) -> Query {
        out.iter()
            .find_map(|r| match r {
                TrayRequest::Query(q) => Some(q.clone()),
                _ => None,
            })
            .expect("a search was sent")
    }

    fn with_music() -> Model {
        let mut m = connected();
        m.search(r#"audio:|video: in:"D:\Music""#);
        m.save_search(&m.text.clone(), Some("music")).unwrap();
        m.search("video:");
        m.save_search(&m.text.clone(), Some("video2")).unwrap();
        m.search("");
        m.take_outbox();
        m.take_saved_changed();
        m
    }

    #[test]
    fn the_offline_tick_is_sent_and_a_change_searches_again() {
        let mut m = connected();
        m.search("enya");
        assert!(!sent_query(&m.take_outbox()).include_offline);
        m.set_offline(true);
        assert!(m.offline());
        let out = m.take_outbox();
        assert!(out.iter().any(|r| matches!(r, TrayRequest::Cancel { .. })));
        let q = sent_query(&out);
        assert!(q.include_offline);
        assert_eq!(q.text, "enya");
        // The same value again sends nothing.
        m.set_offline(true);
        assert!(m.take_outbox().is_empty());
        // With no search shown, only the value changes.
        m.search("");
        m.take_outbox();
        m.set_offline(false);
        assert!(
            m.take_outbox()
                .iter()
                .all(|r| !matches!(r, TrayRequest::Query(_)))
        );
        m.search("enya");
        assert!(!sent_query(&m.take_outbox()).include_offline);
    }

    #[test]
    fn a_source_says_what_it_replaces_and_what_it_has_replaced() {
        let folder = |volume, root: &str| SourceStatus {
            volume,
            root: root.into(),
            folder: true,
            ..source(SourceState::Online, 0)
        };
        let drive = |replaces| SourceStatus {
            volume: 9,
            root: r"D:\".into(),
            replaces,
            entries: 500,
            ..source(SourceState::Updating, 500)
        };
        let old = [
            folder(1, r"D:\Photos"),
            folder(2, r"D:\Music"),
            folder(3, r"D:\Films"),
            folder(4, r"D:\Work"),
        ];
        let text = |n: usize| {
            let new = drive((1..=n as u32).collect());
            source_notes(&new, &old).pop()
        };
        assert_eq!(text(0), None);
        assert_eq!(
            text(1).unwrap(),
            r"Takes the place of D:\Photos when it is indexed."
        );
        assert_eq!(
            text(2).unwrap(),
            r"Takes the place of D:\Photos and D:\Music when it is indexed."
        );
        assert_eq!(
            text(4).unwrap(),
            r"Takes the place of D:\Photos, D:\Music, D:\Films and 1 more when it is indexed."
        );

        let mut m = connected();
        let mut told = |sources| {
            m.on_event(Event::Reply(ServiceReply::Status(status(sources, true))));
            m.replaced.clone()
        };
        let [photos, music, ..] = old;
        let both = vec![photos.clone(), music, drive(vec![1, 2])];
        assert_eq!(entries_searched(&both), 20, "not found yet, not counted");
        assert_eq!(told(both.clone()), None);
        // Taken out before it was done: nothing was replaced.
        assert_eq!(told(vec![photos]), None);
        // The folders removed by hand while the drive is still read.
        told(both.clone());
        assert_eq!(told(vec![drive(vec![])]), None);
        told(both);
        let read = SourceStatus {
            state: SourceState::Online,
            ..drive(vec![])
        };
        assert_eq!(
            told(vec![read]).unwrap(),
            r"D:\ is indexed and took the place of D:\Photos and D:\Music."
        );
        m.remove(9);
        assert_eq!(m.replaced, None);
    }

    #[test]
    fn too_little_room_for_the_index_is_told() {
        use core_protocol::message::Space;
        let mut s = status(Vec::new(), true);
        assert_eq!(low_space(&s), None, "not known");
        let mut with = |free: u64, needed: u64| {
            s.space = Some(Space { free, needed });
            low_space(&s)
        };
        assert_eq!(with(1 << 30, 5), None);
        assert_eq!(with(3 << 30, 3 << 30), None);
        assert_eq!(
            with(600 << 20, 5).unwrap(),
            "The drive with the index has 600 MB free. CenterSearch needs 1.0 GB there \
             to go on saving the index and the text read from your files. Free up space on it."
        );
        assert!(with(2 << 30, 3 << 30).unwrap().contains("needs 3.0 GB"));
    }

    #[test]
    fn the_storage_lines_name_both_files_and_their_total() {
        let with = |entries| SourceStatus {
            entries,
            ..source(SourceState::Online, 0)
        };
        let mut s = status(vec![with(3_000), with(120)], true);
        let texts = |s: &Status| storage(s).map(|(_, text)| text);
        assert_eq!(texts(&s), ["Not saved yet", "None", "0 bytes"]);
        s.index_bytes = 412 << 20;
        s.images.stored_bytes = 38 << 20;
        assert_eq!(
            texts(&s),
            [
                "412 MB, 3,120 files and folders",
                "None. The empty file for it takes 38 MB.",
                "450 MB",
            ]
        );
        s.images.stored_any = true;
        assert_eq!(texts(&s)[1], "38 MB, encrypted");
    }

    #[test]
    fn saving_a_keyword_the_box_already_uses_searches_again() {
        let mut m = connected();
        m.search("music: x");
        m.take_outbox();
        m.save_search("ext:wav", None).unwrap();
        assert!(m.take_outbox().is_empty());
        m.save_search("ext:mp3", Some("music")).unwrap();
        let sent = m.take_outbox();
        let again = sent.iter().any(
            |r| matches!(r, TrayRequest::Query(q) if q.text == "music: x" && q.shortcuts.len() == 1),
        );
        assert!(again, "{sent:?}");
    }

    #[test]
    fn a_search_sends_the_saved_searches_it_uses() {
        let mut m = with_music();
        m.search("music: enya");
        let q = sent_query(&m.take_outbox());
        assert_eq!(q.text, "music: enya");
        assert_eq!(q.shortcuts.len(), 1);
        assert_eq!(q.shortcuts[0].name, "music");
        assert_eq!(m.explain(), r#"music: = audio:|video: in:"D:\Music""#);
        m.search("enya");
        assert!(sent_query(&m.take_outbox()).shortcuts.is_empty());
        assert_eq!(m.explain(), "");
    }

    #[test]
    fn choosing_a_saved_search_puts_it_in_the_box() {
        let mut m = with_music();
        m.search("no shortcut here");
        m.save_search(&m.text.clone(), None).unwrap();
        m.search("");
        m.take_outbox();
        m.choose_saved(0);
        assert_eq!(m.text, "music: ");
        assert!(!sent_query(&m.take_outbox()).shortcuts.is_empty());
        m.choose_saved(2);
        assert_eq!(m.text, "no shortcut here");
    }

    #[test]
    fn saving_refuses_a_bad_name_and_marks_the_file_changed() {
        let mut m = with_music();
        m.search("x");
        assert!(m.save_search(&m.text.clone(), Some("size")).is_err());
        assert!(!m.take_saved_changed());
        m.save_search(&m.text.clone(), Some("x")).unwrap();
        assert!(m.take_saved_changed());
    }

    #[test]
    fn a_saved_search_keeps_its_sort_and_columns() {
        let mut m = with_music();
        let by_size = Sort {
            key: SortKey::Size,
            descending: true,
        };
        let by_name = Sort {
            key: SortKey::Name,
            descending: false,
        };
        m.set_sort(by_name);
        m.search("music: enya");
        m.set_sort(by_size);
        assert!(m.take_saved_changed());
        m.remember_columns([0.3, 0.1, 0.2, 0.1, 0.2, 0.1]);
        // Leaving the box keeps what is shown.
        m.search("other");
        assert_eq!(m.sort(), by_size);
        m.set_sort(by_name);
        assert!(m.take_columns().is_none());
        m.take_outbox();
        // Using it again brings them back.
        m.search("music:");
        assert_eq!(m.sort(), by_size);
        assert_eq!(sent_query(&m.take_outbox()).sort, by_size);
        assert_eq!(m.take_columns(), Some([0.3, 0.1, 0.2, 0.1, 0.2, 0.1]));
        // Typing more while it stays first applies nothing again.
        m.set_sort(by_name);
        m.search("music: e");
        assert_eq!(m.sort(), by_name);
        // Unticked: nothing kept.
        let i = m.saved().find("video2").unwrap();
        m.set_keep(i, Keep::Sort, false);
        m.search("video2:");
        m.set_sort(by_size);
        m.search("");
        m.set_sort(by_name);
        m.search("video2:");
        assert_eq!(m.sort(), by_name);
    }

    #[test]
    fn a_saved_search_changed_in_settings_is_sent_again() {
        let mut m = with_music();
        m.search("music:");
        m.take_outbox();
        m.change_saved(0, "audio:", Some("music")).unwrap();
        let q = sent_query(&m.take_outbox());
        assert_eq!(q.shortcuts[0].text, "audio:");
        assert!(m.change_saved(0, "music:", Some("music")).is_err());
        m.remove_saved(0);
        assert!(m.take_saved_changed());
        assert!(sent_query(&m.take_outbox()).shortcuts.is_empty());
    }

    #[test]
    fn past_the_limits_the_search_is_not_sent() {
        let mut m = connected();
        let names: Vec<String> = (0..=MAX_SHORTCUTS).map(|i| format!("s{i}")).collect();
        for n in &names {
            m.search("x");
            m.save_search(&m.text.clone(), Some(n)).unwrap();
        }
        m.take_outbox();
        let all: Vec<String> = names.iter().map(|n| format!("{n}:")).collect();
        m.search(&all.join(" "));
        let out = m.take_outbox();
        assert!(!out.iter().any(|r| matches!(r, TrayRequest::Query(_))));
        assert!(m.query_error.as_deref().unwrap().contains("saved searches"));
        assert!(!m.searching());
        // A search text the message layer would refuse is not sent either.
        m.search(&"é".repeat(MAX_QUERY_TEXT / 2 + 1));
        assert!(
            !m.take_outbox()
                .iter()
                .any(|r| matches!(r, TrayRequest::Query(_)))
        );
        assert!(m.query_error.as_deref().unwrap().contains("4 KB"));
    }
}
