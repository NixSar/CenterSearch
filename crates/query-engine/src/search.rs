//! Runs a query against the index.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashSet;

use index_store::fold::{composed, fold_into};
use index_store::{
    EntryFilter, EntryView, Index, PathFilter, SearchRequest, SearchResult, SortKey, StopTest,
    VolumeId,
};

use crate::glob;
use crate::parse::{Alt, Group, Query, SEP, Test};

/// Order and rows asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Options {
    pub sort: SortKey,
    pub descending: bool,
    /// Rows `start` up to, not including, `end`, in sorted order.
    pub start: u32,
    pub end: u32,
    /// Only these volumes; all when `None`.
    pub volumes: Option<Vec<VolumeId>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            sort: SortKey::Name,
            descending: false,
            start: 0,
            end: 60,
            volumes: None,
        }
    }
}

/// Files by their full paths. The names say at once that a file is not one
/// of them.
#[derive(Debug, Default)]
struct Files {
    names: HashSet<String>,
    paths: HashSet<String>,
}

impl Files {
    fn new(paths: impl IntoIterator<Item = String>) -> Self {
        let paths: HashSet<String> = paths.into_iter().collect();
        let names = paths
            .iter()
            .map(|p| p.rsplit(SEP).next().unwrap_or(p).to_owned())
            .collect();
        Self { names, paths }
    }
}

/// The files whose text matches a search term, and those `content:`, `ocrtext:` and `doctext:` ask for.
#[derive(Debug, Default)]
pub struct TextFound {
    found: Files,
    /// One for each of [`Query::in_text`].
    sets: Vec<Files>,
}

impl TextFound {
    pub fn new(paths: impl IntoIterator<Item = String>) -> Self {
        Self {
            found: Files::new(paths),
            sets: Vec::new(),
        }
    }

    /// Adds the files that hold what each of [`Query::in_text`] asks, in
    /// its order.
    #[must_use]
    pub fn with_sets(mut self, sets: impl IntoIterator<Item = Vec<String>>) -> Self {
        self.sets = sets.into_iter().map(Files::new).collect();
        self
    }

    /// Whether no file is found by its text besides those found by name.
    pub fn is_empty(&self) -> bool {
        self.found.paths.is_empty()
    }

    pub fn len(&self) -> usize {
        self.found.paths.len()
    }

    /// Whether the text of the file at this full path holds something
    /// that was looked for.
    pub fn holds(&self, path: &str) -> bool {
        self.found.paths.contains(path) || self.sets.iter().any(|s| s.paths.contains(path))
    }
}

/// Runs `query` and returns the total and the rows asked for.
pub fn search(index: &Index, query: &Query, options: &Options) -> SearchResult {
    search_with(index, query, options, None)
}

/// Runs `query`, with the files in `text` found as well: their text
/// matched what the query asks of a name, so of them only the query's
/// other tests are asked. They come after the files found by name.
pub fn search_with(
    index: &Index,
    query: &Query,
    options: &Options,
    text: Option<&TextFound>,
) -> SearchResult {
    search_until(index, query, options, text, None)
}

/// [`search_with`], ended early once `stop` says so (see
/// [`SearchRequest::stop`]).
pub fn search_until(
    index: &Index,
    query: &Query,
    options: &Options,
    text: Option<&TextFound>,
    stop: Option<&StopTest>,
) -> SearchResult {
    let sets: &[Files] = text.map_or(&[], |t| &t.sets);
    // Not looked up, or not to be: nothing is known of any file.
    if sets.len() != query.in_text.len() {
        return SearchResult::default();
    }
    let (with_path, plain): (Vec<&Group>, Vec<&Group>) = query
        .groups
        .iter()
        .partition(|g| g.0.iter().any(|a| a.test.needs_path()));
    // Of a file found by its text: every test but those of text in the
    // name.
    let text_plain: Vec<&Group> = plain.iter().copied().filter(|g| !g.is_text()).collect();
    let text_with_path: Vec<&Group> = with_path.iter().copied().filter(|g| !g.is_text()).collect();
    let mut folders = Vec::new();
    for g in &query.groups {
        for a in &g.0 {
            folders_of(&a.test, &mut folders);
        }
    }
    // Sets a file must be in: its name tells most that are not, without
    // their paths.
    let must: Vec<&Files> = query
        .groups
        .iter()
        .filter_map(|g| match g.0.as_slice() {
            [
                Alt {
                    test: Test::InText(n),
                    negate: false,
                },
            ] => sets.get(*n),
            _ => None,
        })
        .collect();
    let named = |v: &EntryView| {
        must.is_empty() || (!v.is_dir && must.iter().all(|s| s.names.contains(v.name)))
    };
    let filter = |v: &EntryView| named(v) && check(&plain, &folders, sets, v, "");
    let path_filter = |v: &EntryView, p: &str| check(&with_path, &folders, sets, v, p);
    let also_filter = |v: &EntryView| {
        !v.is_dir
            && text.is_some_and(|t| t.found.names.contains(v.name))
            && check(&text_plain, &folders, sets, v, "")
    };
    let also_path = |v: &EntryView, p: &str| {
        text.is_some_and(|t| t.found.paths.contains(p))
            && check(&text_with_path, &folders, sets, v, p)
    };
    let also = text
        .filter(|t| !t.is_empty())
        .map(|_| (&also_filter as &EntryFilter, &also_path as &PathFilter));
    let req = SearchRequest {
        terms: query.words.clone(),
        match_case: false,
        sort: options.sort,
        descending: options.descending,
        start: options.start,
        end: options.end,
        volumes: options.volumes.clone(),
        filter: (!plain.is_empty() || !must.is_empty()).then_some(&filter as &EntryFilter),
        path_filter: (!with_path.is_empty()).then_some(&path_filter as &PathFilter),
        folders: folders.iter().map(|f| f.to_vec()).collect(),
        also,
        stop,
    };
    index.search(&req)
}

thread_local! {
    /// Folded name and path, reused from entry to entry.
    static BUFS: RefCell<(Vec<u8>, Vec<u8>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

/// The folders `in:` asks about, in the form `SearchRequest::folders`
/// takes (as the parser writes them): the query's own values, so an `in:`
/// test finds its number by where its value lives, without comparing bytes.
fn folders_of<'q>(t: &'q Test, out: &mut Vec<&'q [u8]>) {
    match t {
        Test::Below(prefix) => out.push(prefix),
        Test::Both(a, b) => {
            folders_of(a, out);
            folders_of(b, out);
        }
        Test::Saved(groups, ..) => {
            for g in groups {
                for a in &g.0 {
                    folders_of(&a.test, out);
                }
            }
        }
        _ => {}
    }
}

fn check(
    groups: &[&Group],
    folders: &[&[u8]],
    sets: &[Files],
    view: &EntryView,
    path: &str,
) -> bool {
    BUFS.with(|b| {
        let mut b = b.borrow_mut();
        let (name_buf, path_buf) = &mut *b;
        let mut e = Entry {
            view,
            folders,
            sets,
            path,
            name_buf,
            name_ready: false,
            path_buf,
            path_ready: false,
        };
        groups
            .iter()
            .all(|g| g.0.iter().any(|a| e.test(&a.test) != a.negate))
    })
}

/// Whether a date is known and from `lo` up to, not including, `hi`.
/// Unknown is 0, and where Windows kept a file time of 0, the start of 1601.
fn dated(date: i64, lo: i64, hi: i64) -> bool {
    const FILE_TIME_ZERO: i64 = -11_644_473_600;
    date != 0 && date != FILE_TIME_ZERO && (lo..hi).contains(&date)
}

/// The rest of `path` after `prefix`, when `path`, folded, starts with it
/// and goes on past it. Folds only as much of the path as the prefix needs.
fn after<'p>(path: &'p str, prefix: &[u8]) -> Option<&'p str> {
    let mut at = 0;
    let mut buf = [0u8; 4];
    let mut chars = path.chars();
    while at < prefix.len() {
        let c = chars.next()?;
        for l in c.to_lowercase() {
            let b = l.encode_utf8(&mut buf).as_bytes();
            if prefix.len() - at < b.len() || prefix[at..at + b.len()] != *b {
                return None;
            }
            at += b.len();
        }
    }
    let rest = chars.as_str();
    (!rest.is_empty()).then_some(rest)
}

fn bytes(text: Cow<'_, str>) -> Cow<'_, [u8]> {
    match text {
        Cow::Borrowed(t) => Cow::Borrowed(t.as_bytes()),
        Cow::Owned(t) => Cow::Owned(t.into_bytes()),
    }
}

/// One entry being tested, with its folded name and path made on first use.
struct Entry<'a, 'b> {
    view: &'a EntryView<'a>,
    folders: &'a [&'a [u8]],
    sets: &'a [Files],
    path: &'a str,
    name_buf: &'b mut Vec<u8>,
    name_ready: bool,
    path_buf: &'b mut Vec<u8>,
    path_ready: bool,
}

impl Entry<'_, '_> {
    fn folded_name(&mut self) -> &[u8] {
        if !self.name_ready {
            self.name_buf.clear();
            fold_into(self.view.name, self.name_buf);
            self.name_ready = true;
        }
        self.name_buf
    }

    fn folded_path(&mut self) -> &[u8] {
        if !self.path_ready {
            self.path_buf.clear();
            fold_into(self.path, self.path_buf);
            self.path_ready = true;
        }
        self.path_buf
    }

    /// The text a name or path test looks at.
    fn text(&mut self, case: bool, path: bool) -> Cow<'_, [u8]> {
        match (case, path) {
            (true, false) => bytes(composed(self.view.name)),
            (true, true) => bytes(composed(self.path)),
            (false, false) => Cow::Borrowed(self.folded_name()),
            (false, true) => Cow::Borrowed(self.folded_path()),
        }
    }

    fn test(&mut self, t: &Test) -> bool {
        let v = self.view;
        match t {
            Test::Text {
                finder, case, path, ..
            } => finder.find(&self.text(*case, *path)).is_some(),
            Test::Wild {
                pattern,
                case,
                path,
            } => std::str::from_utf8(&self.text(*case, *path))
                .is_ok_and(|s| glob::matches(pattern, s)),
            Test::Regex(r) => r.is_match(&composed(v.name)),
            Test::Ext(list) => {
                !v.is_dir
                    && v.name.rfind('.').is_some_and(|dot| {
                        let name = self.folded_name();
                        // Folding may change byte lengths: find the dot again.
                        let dot = name.iter().rposition(|&b| b == b'.').unwrap_or(dot);
                        let ext = &name[dot + 1..];
                        list.iter().any(|e| e.as_bytes() == ext)
                    })
            }
            Test::Size(lo, hi) => !v.is_dir && (*lo..=*hi).contains(&v.size),
            Test::Modified(lo, hi) => dated(v.modified, *lo, *hi),
            Test::Created(lo, hi) => dated(v.created, *lo, *hi),
            Test::Below(prefix) => self
                .folders
                .iter()
                .position(|f| std::ptr::eq(*f, prefix.as_slice()))
                .is_some_and(|i| v.below(i)),
            // An accent may be a character of its own (from U+0300 on):
            // only the whole folded path has it in one form.
            Test::Parent(prefix) if self.path.bytes().any(|b| b >= 0xCC) => self
                .folded_path()
                .strip_prefix(prefix.as_slice())
                .is_some_and(|rest| !rest.is_empty() && !rest.contains(&(SEP as u8))),
            Test::Parent(prefix) => {
                after(self.path, prefix).is_some_and(|rest| !rest.contains(SEP))
            }
            Test::Attributes {
                dir,
                hidden,
                system,
            } => (!dir || v.is_dir) && (!hidden || v.hidden) && (!system || v.system),
            Test::Files => !v.is_dir,
            Test::Folders => v.is_dir,
            Test::Both(a, b) => self.test(a) && self.test(b),
            Test::InText(n) => {
                !v.is_dir
                    && self
                        .sets
                        .get(*n)
                        .is_some_and(|s| s.paths.contains(self.path))
            }
            // Turned into a set when the search term was read.
            Test::Inside(_) => false,
            Test::Visible => !v.hidden && !v.system,
            Test::Saved(groups, ..) => groups
                .iter()
                .all(|g| g.0.iter().any(|a| self.test(&a.test) != a.negate)),
        }
    }
}
