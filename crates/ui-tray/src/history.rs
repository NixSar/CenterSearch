//! The searches made before, kept in `history.toml` in the user settings
//! folder, the newest first. The file is plain text; its contents are
//! never logged and never sent anywhere.

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use core_protocol::message::MAX_QUERY_TEXT;
use serde::{Deserialize, Serialize};

use crate::user_file::{self, Loaded};

pub const FILE_NAME: &str = "history.toml";
/// Most searches kept.
pub const MAX: usize = 1000;
/// Searches listed under the empty search box.
pub const LISTED: usize = 10;
/// A search left unchanged for this long is kept.
pub const SETTLED: Duration = Duration::from_secs(3);

/// One search.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub text: String,
    /// When it was last made: seconds since 1970, UTC.
    pub at: i64,
}

/// Everything in `history.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct History {
    /// Settings > Search > "Keep search history".
    #[serde(default = "yes")]
    keep: bool,
    /// The newest first, each text once.
    #[serde(default, rename = "search")]
    entries: Vec<Entry>,
}

fn yes() -> bool {
    true
}

impl Default for History {
    fn default() -> Self {
        Self {
            keep: true,
            entries: Vec::new(),
        }
    }
}

impl History {
    pub fn keep(&self) -> bool {
        self.keep
    }

    /// Turned off, what was kept goes.
    pub fn set_keep(&mut self, on: bool) {
        self.keep = on;
        if !on {
            self.clear();
        }
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }

    pub fn remove(&mut self, text: &str) {
        self.entries.retain(|e| e.text != text);
    }

    /// Puts a search at the top. Whether it was not there before; `None`
    /// when it is not kept.
    fn add(&mut self, text: &str, at: i64) -> Option<bool> {
        if !self.keep || !keepable(text) {
            return None;
        }
        let before = self.entries.len();
        self.remove(text);
        let new = self.entries.len() == before;
        let text = text.to_owned();
        self.entries.insert(0, Entry { text, at });
        self.entries.truncate(MAX);
        Some(new)
    }

    /// What completes `typed`: the newest search that starts the same way,
    /// upper and lower case alike, and the part of it to show after what is
    /// typed.
    pub fn complete(&self, typed: &str) -> Option<(&str, &str)> {
        if typed.trim().is_empty() {
            return None;
        }
        self.entries.iter().find_map(|e| {
            let rest = after(&e.text, typed)?;
            (!rest.is_empty()).then_some((e.text.as_str(), rest))
        })
    }

    /// The searches that hold `part`, upper and lower case alike.
    pub fn holding(&self, part: &str) -> Vec<&Entry> {
        let part = part.trim().to_lowercase();
        self.entries
            .iter()
            .filter(|e| part.is_empty() || e.text.to_lowercase().contains(&part))
            .collect()
    }

    fn usable(&self) -> bool {
        self.entries.len() <= MAX
            && (self.keep || self.entries.is_empty())
            && self.entries.iter().all(|e| keepable(&e.text))
    }
}

fn keepable(text: &str) -> bool {
    !text.is_empty()
        && text.trim() == text
        && text.len() <= MAX_QUERY_TEXT
        && !text.contains(char::is_control)
}

/// The rest of `text` after `start`, upper and lower case alike.
fn after<'t>(text: &'t str, start: &str) -> Option<&'t str> {
    let mut chars = text.chars();
    for c in start.chars() {
        if !chars.next()?.to_lowercase().eq(c.to_lowercase()) {
            return None;
        }
    }
    Some(chars.as_str())
}

/// Decides which searches in the box are kept.
#[derive(Debug)]
pub struct Watch {
    text: String,
    since: Instant,
    /// The text is kept already.
    kept: bool,
    /// Kept, and new, on the way to the text typed now: "inv" while
    /// "invoice" is typed.
    on_the_way: Option<String>,
}

impl Watch {
    pub fn new(now: Instant) -> Self {
        Self {
            text: String::new(),
            since: now,
            kept: false,
            on_the_way: None,
        }
    }

    /// The text in the box now. A search that ran for [`SETTLED`]
    /// unchanged is kept; `runs`: the text is a search that can be read.
    /// Whether the history changed.
    pub fn see(
        &mut self,
        history: &mut History,
        text: &str,
        runs: bool,
        now: Instant,
        at: i64,
    ) -> bool {
        let text = text.trim();
        if text != self.text {
            // A word typed on; after a space a further word begins, and the
            // search before it was a whole one.
            let typed_on = |before: &String| {
                let rest = text.strip_prefix(before.as_str());
                rest.is_some_and(|r| !r.starts_with(char::is_whitespace))
            };
            if !self.on_the_way.as_ref().is_some_and(typed_on) {
                self.on_the_way = None;
            }
            text.clone_into(&mut self.text);
            self.since = now;
            self.kept = false;
        }
        if self.kept || !runs || now.duration_since(self.since) < SETTLED {
            return false;
        }
        let Some(new) = self.keep(history, at) else {
            return false;
        };
        self.on_the_way = new.then(|| self.text.clone());
        true
    }

    /// The text was put in the box whole, not typed on from the one before.
    pub fn put(&mut self) {
        self.on_the_way = None;
    }

    /// The search in the box was used: it is kept at once. Whether the
    /// history changed.
    pub fn used(&mut self, history: &mut History, at: i64) -> bool {
        // Also when it was removed since it was kept.
        let there = history.entries.iter().any(|e| e.text == self.text);
        let kept = !(self.kept && there) && self.keep(history, at).is_some();
        // Used, so it stays, whatever is typed on from it.
        self.on_the_way = None;
        kept
    }

    /// Whether the text is new in the history; `None` when it is not kept.
    fn keep(&mut self, history: &mut History, at: i64) -> Option<bool> {
        let new = history.add(&self.text, at)?;
        self.kept = true;
        if let Some(before) = self.on_the_way.take()
            && before != self.text
        {
            history.remove(&before);
        }
        Some(new)
    }
}

/// Going back through the searches with Up.
#[derive(Debug)]
pub struct Recall {
    /// What was in the box before.
    typed: String,
    /// The searches as they were then, the newest first.
    texts: Vec<String>,
    at: usize,
}

impl Recall {
    /// The first step back; `None` without an older search.
    pub fn begin(history: &History, typed: &str) -> Option<Self> {
        let texts: Vec<String> = history
            .entries
            .iter()
            .filter(|e| e.text != typed.trim())
            .map(|e| e.text.clone())
            .collect();
        (!texts.is_empty()).then(|| Self {
            typed: typed.to_owned(),
            texts,
            at: 0,
        })
    }

    pub fn text(&self) -> &str {
        &self.texts[self.at]
    }

    pub fn older(&mut self) {
        self.at = (self.at + 1).min(self.texts.len() - 1);
    }

    /// One step to newer ones; past the newest, what was typed.
    pub fn newer(mut self) -> Result<Self, String> {
        if self.at == 0 {
            return Err(self.typed);
        }
        self.at -= 1;
        Ok(self)
    }
}

/// The file's place.
pub fn path() -> io::Result<PathBuf> {
    Ok(crate::folders::user_settings()?.join(FILE_NAME))
}

pub fn load(path: &Path) -> Loaded<History> {
    user_file::load(path, "The search history", History::usable)
}

/// Deletes the damaged files that were set aside: they hold searches too.
pub fn delete_set_aside(path: &Path) -> io::Result<()> {
    for file in user_file::all_set_aside(path) {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(())
}

pub fn is_set_aside(path: &Path) -> bool {
    !user_file::all_set_aside(path).is_empty()
}

pub fn save(path: &Path, history: &History) -> io::Result<()> {
    user_file::save(path, history)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(newest_first: &[&str]) -> History {
        let mut h = History::default();
        for (i, t) in newest_first.iter().rev().enumerate() {
            h.add(t, i as i64 + 1);
        }
        h
    }

    fn texts(h: &History) -> Vec<&str> {
        h.entries().iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn the_newest_is_first_each_once_and_at_most_1000() {
        let mut h = history(&["b", "a"]);
        assert_eq!(h.add("a", 9), Some(false));
        assert_eq!(texts(&h), ["a", "b"]);
        assert_eq!(h.entries()[0].at, 9);
        for i in 0..MAX {
            assert_eq!(h.add(&format!("n{i}"), 10), Some(true));
        }
        assert_eq!(h.entries().len(), MAX);
        assert_eq!(texts(&h)[0], "n999");
        assert!(!texts(&h).contains(&"a"));
        let long = "x".repeat(MAX_QUERY_TEXT + 1);
        for bad in ["", &long] {
            assert_eq!(h.add(bad, 11), None);
        }
    }

    #[test]
    fn turned_off_it_is_empty_and_keeps_nothing() {
        let mut h = history(&["a"]);
        h.set_keep(false);
        assert!(h.is_empty() && h.add("b", 1).is_none());
        h.set_keep(true);
        assert_eq!(h.add("b", 1), Some(true));
    }

    #[test]
    fn typing_is_completed_with_the_newest_that_starts_so() {
        let h = history(&["Invoice 2048", "invoice", "Reçus: 2026", "x"]);
        assert_eq!(h.complete("inv"), Some(("Invoice 2048", "oice 2048")));
        assert_eq!(h.complete("invoice "), Some(("Invoice 2048", "2048")));
        assert_eq!(h.complete("REÇ"), Some(("Reçus: 2026", "us: 2026")));
        for none in ["", " ", "x", "oice", "invoice 2048"] {
            assert_eq!(h.complete(none), None, "{none:?}");
        }
        assert_eq!(h.holding("2048").len(), 1);
        assert_eq!(h.holding("REÇ").len(), 1);
        assert_eq!(h.holding(" ").len(), 4);
    }

    #[test]
    fn a_search_left_alone_is_kept_and_half_typed_ones_are_not() {
        let start = Instant::now();
        let at = |s: u64| start + Duration::from_secs(s);
        let mut h = History::default();
        let mut w = Watch::new(start);
        assert!(!w.see(&mut h, "in", true, at(0), 1));
        assert!(!w.see(&mut h, "inv", true, at(1), 1));
        assert!(!w.see(&mut h, "inv", true, at(3), 1));
        // Left for 3 seconds on the way.
        assert!(w.see(&mut h, "inv", true, at(4), 1));
        assert!(!w.see(&mut h, "inv", true, at(9), 1), "once");
        assert!(!w.see(&mut h, "invoice", true, at(10), 1));
        assert!(w.see(&mut h, "invoice ", true, at(13), 1));
        assert_eq!(texts(&h), ["invoice"], "in place of \"inv\"");
        // A search that cannot be read is not kept.
        assert!(!w.see(&mut h, "size:", false, at(14), 1));
        assert!(!w.see(&mut h, "size:", false, at(20), 1));
        // A whole word stays when another follows it.
        assert!(!w.see(&mut h, "invoice tax", true, at(20), 1));
        assert!(w.see(&mut h, "invoice tax", true, at(23), 1));
        assert_eq!(texts(&h), ["invoice tax", "invoice"]);
        h.remove("invoice tax");
        // An older search is not lost to a longer one typed on from it.
        assert!(!w.see(&mut h, "invoice", true, at(31), 1));
        assert!(w.see(&mut h, "invoice", true, at(34), 1));
        assert!(!w.see(&mut h, "invoices", true, at(35), 1));
        assert!(w.see(&mut h, "invoices", true, at(38), 1));
        assert_eq!(texts(&h), ["invoices", "invoice"]);
    }

    #[test]
    fn a_search_that_is_used_is_kept_at_once() {
        let now = Instant::now();
        let mut h = History::default();
        let mut w = Watch::new(now);
        w.see(&mut h, "tax", true, now, 5);
        assert!(w.used(&mut h, 5));
        assert!(!w.used(&mut h, 6));
        w.see(&mut h, "taxes", true, now, 7);
        assert!(w.used(&mut h, 7));
        assert_eq!(texts(&h), ["taxes", "tax"], "a used one stays");
        // Put in the box whole: not typed on from the one before.
        let later = |s: u64| now + Duration::from_secs(s);
        w.see(&mut h, "c", true, now, 8);
        assert!(w.see(&mut h, "c", true, later(3), 8));
        w.put();
        w.see(&mut h, "car", true, later(3), 9);
        assert!(w.see(&mut h, "car", true, later(6), 9));
        assert_eq!(texts(&h), ["car", "c", "taxes", "tax"]);
    }

    #[test]
    fn a_removed_search_comes_back_only_when_it_is_used_again() {
        let now = Instant::now();
        let later = |s: u64| now + Duration::from_secs(s);
        let mut h = History::default();
        let mut w = Watch::new(now);
        w.see(&mut h, "tax", true, now, 1);
        assert!(w.see(&mut h, "tax", true, later(3), 1));
        h.clear();
        assert!(!w.see(&mut h, "tax", true, later(9), 2));
        assert!(w.used(&mut h, 3));
        assert_eq!(texts(&h), ["tax"]);
        // Turned off and on again with the search still in the box.
        h.set_keep(false);
        w.see(&mut h, "bill", true, later(10), 4);
        assert!(!w.see(&mut h, "bill", true, later(13), 4));
        h.set_keep(true);
        assert!(w.see(&mut h, "bill", true, later(14), 4));
    }

    #[test]
    fn up_goes_back_and_down_returns_to_what_was_typed() {
        let h = history(&["c", "b", "a"]);
        let mut r = Recall::begin(&h, "c").unwrap();
        assert_eq!(r.text(), "b", "not the one in the box");
        r.older();
        r.older();
        assert_eq!(r.text(), "a");
        let r = r.newer().unwrap();
        assert_eq!(r.text(), "b");
        assert_eq!(r.newer().unwrap_err(), "c");
        assert!(Recall::begin(&history(&["c"]), "c ").is_none());
        assert!(Recall::begin(&History::default(), "").is_none());
    }

    #[test]
    fn saved_and_read_back_and_a_damaged_file_is_set_aside() {
        let base = test_folders::small();
        let dir = base.join("unit").join("ui-tray").join("history");
        let _ = std::fs::remove_dir_all(&dir);
        let p = dir.join(FILE_NAME);
        assert_eq!(load(&p).value, History::default());
        let h = history(&["ocrtext:\"Reçu 7\" | x", "a"]);
        save(&p, &h).unwrap();
        let l = load(&p);
        assert!(l.writable && l.problem.is_none());
        assert_eq!(l.value, h);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&p).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        for damaged in [
            "search = 3",
            "unknown = 1",
            "[[search]]\ntext = \" a\"\nat = 1",
        ] {
            std::fs::write(&p, damaged).unwrap();
            let l = load(&p);
            assert!(l.value.is_empty() && l.problem.is_some() && l.writable);
            assert!(!p.exists());
            assert!(is_set_aside(&p));
            delete_set_aside(&p).unwrap();
            assert!(!is_set_aside(&p));
            delete_set_aside(&p).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
