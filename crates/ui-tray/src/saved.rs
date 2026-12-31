//! Saved searches and their shortcuts, kept in `searches.toml` in the user
//! settings folder.
//!
//! A saved search is its text and, if wanted, a shortcut name. `name:` in
//! the search box stands for the saved search as one unit: the tray app
//! sends the saved texts a search uses along with it, and query-engine
//! reads each one as a search of its own. Saved texts may use other
//! shortcuts; they keep the names, so a change to one shows in every saved
//! search that uses it.
//!
//! A saved search can also keep the sort and the column widths last used
//! with it.

use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

use core_protocol::message::{
    MAX_QUERY_TEXT, MAX_SHORTCUT_TEXT, MAX_SHORTCUTS, Shortcut, Sort, shortcut_name_problem,
};
use query_engine::same_keyword;
use serde::{Deserialize, Serialize};

use crate::columns;
use crate::user_file::{self, Loaded};

pub const FILE_NAME: &str = "searches.toml";
/// Most saved searches.
pub const MAX_SAVED: usize = 500;
/// Longest saved text, in characters.
pub const MAX_TEXT_CHARS: usize = 4096;
/// Most saved searches inside one another.
pub const MAX_DEPTH: usize = query_engine::SHORTCUT_DEPTH;

/// One saved search.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SavedSearch {
    pub text: String,
    /// The shortcut name, kept as typed; `None` for a search picked from the
    /// list only.
    #[serde(default)]
    pub shortcut: Option<String>,
    /// Keep the sort last used with it.
    #[serde(default)]
    pub keep_sort: bool,
    /// Keep the column widths last used with it.
    #[serde(default)]
    pub keep_columns: bool,
    /// Read, so a file that holds it is not refused, and never written.
    #[serde(default, skip_serializing)]
    keep_panes: bool,
    /// The sort last used with it, while `keep_sort`.
    #[serde(default)]
    pub sort: Option<Sort>,
    /// The column widths last used with it, while `keep_columns`.
    #[serde(default, deserialize_with = "columns::saved")]
    pub columns: Option<columns::Widths>,
    /// Shortcuts it uses that were removed: shown as broken until a saved
    /// search of that name exists again.
    #[serde(default)]
    pub missing: Vec<String>,
}

impl SavedSearch {
    fn new(text: &str, shortcut: Option<&str>, keep: bool) -> Self {
        Self {
            text: text.to_owned(),
            shortcut: shortcut.map(str::to_owned),
            keep_sort: keep,
            keep_columns: keep,
            keep_panes: false,
            sort: None,
            columns: None,
            missing: Vec::new(),
        }
    }

    /// The shortcut the search box takes for this one; `None` also when a
    /// search filter has that name.
    pub fn keyword(&self) -> Option<&str> {
        self.shortcut.as_deref().filter(|n| !is_filter(n))
    }

    /// The shortcut, when a search filter has its name: the filter is used
    /// then.
    pub fn taken(&self) -> Option<&str> {
        self.shortcut.as_deref().filter(|n| is_filter(n))
    }
}

/// Everything in `searches.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Saved {
    /// Settings' tick "New saved searches remember columns and sorting": what a newly saved search starts with.
    #[serde(default = "yes")]
    pub keep_view: bool,
    #[serde(default, rename = "search")]
    pub searches: Vec<SavedSearch>,
}

fn yes() -> bool {
    true
}

impl Default for Saved {
    fn default() -> Self {
        Self {
            keep_view: true,
            searches: Vec::new(),
        }
    }
}

/// A shortcut word in a search text: where its name is, and the name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// Byte range of the name (without the colon).
    pub at: std::ops::Range<usize>,
    pub name: String,
}

fn is_filter(name: &str) -> bool {
    query_engine::FILTERS
        .iter()
        .any(|f| f.keyword.eq_ignore_ascii_case(name))
}

/// Every `name:` in `text` that could be a shortcut, by the search syntax's
/// rules: where a word or a `|` alternative starts, after an optional `!`,
/// outside quotes; not a filter keyword. Whether a saved search has that
/// name is not checked here.
pub fn uses(text: &str) -> Vec<Use> {
    let mut out = Vec::new();
    let mut in_quote = false;
    let mut start: Option<usize> = None;
    for (i, c) in text.char_indices() {
        if c == '"' {
            start.get_or_insert(i);
            in_quote = !in_quote;
        } else if in_quote {
        } else if c == '|' || c.is_whitespace() {
            if let Some(s) = start.take() {
                use_in(text, s, i, &mut out);
            }
        } else {
            start.get_or_insert(i);
        }
    }
    if let Some(s) = start {
        use_in(text, s, text.len(), &mut out);
    }
    out
}

/// The shortcut in the word `text[from..to]`, if it has one.
fn use_in(text: &str, from: usize, to: usize, out: &mut Vec<Use>) {
    let word = &text[from..to];
    // A word that starts with a quote, or with `!` and a quote, is plain
    // text.
    if word.starts_with('"') || word.starts_with("!\"") {
        return;
    }
    let (bang, rest) = match word.strip_prefix('!') {
        Some(r) => (1, r),
        None => (0, word),
    };
    if let Some((name, value)) = rest.split_once(':')
        && shortcut_name_problem(name).is_none()
        && !is_filter(name)
    {
        let at = from + bang;
        out.push(Use {
            at: at..at + name.len(),
            name: name.to_owned(),
        });
        // `name:value` is `name: value`: the value is a word of its own.
        if !value.is_empty() {
            use_in(text, at + name.len() + 1, to, out);
        }
    }
}

impl Saved {
    /// The saved search `text` is: its text, or its keyword and a colon.
    pub fn at(&self, text: &str) -> Option<usize> {
        let text = text.trim();
        let same = |s: &SavedSearch| !text.is_empty() && s.text.trim() == text;
        self.searches
            .iter()
            .position(same)
            .or_else(|| self.find(text.strip_suffix(':')?))
    }

    /// The saved search with the shortcut `name`, case ignored.
    pub fn find(&self, name: &str) -> Option<usize> {
        self.searches
            .iter()
            .position(|s| s.keyword().is_some_and(|n| same_keyword(n, name)))
    }

    /// The saved searches `text` uses directly, in order, each once.
    fn used_by(&self, text: &str) -> Vec<usize> {
        let mut out = Vec::new();
        for i in self.each_use(text) {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        out
    }

    /// The saved searches `text` uses directly, in order, once per use: the
    /// search engine reads a saved search each time it is used.
    fn each_use(&self, text: &str) -> Vec<usize> {
        uses(text)
            .iter()
            .filter_map(|u| self.find(&u.name))
            .collect()
    }

    /// The shortcut names saved search `i` uses directly.
    pub fn uses_of(&self, i: usize) -> Vec<String> {
        self.used_by(&self.searches[i].text)
            .into_iter()
            .filter_map(|j| self.searches[j].shortcut.clone())
            .collect()
    }

    /// The saved searches that use saved search `i` directly, by shortcut.
    pub fn users_of(&self, i: usize) -> Vec<usize> {
        let Some(name) = self.searches[i].shortcut.as_deref() else {
            return Vec::new();
        };
        (0..self.searches.len())
            .filter(|&j| {
                j != i
                    && uses(&self.searches[j].text)
                        .iter()
                        .any(|u| same_keyword(&u.name, name))
            })
            .collect()
    }

    /// The shortcuts saved search `i` still uses that were removed and have
    /// not been saved again.
    pub fn broken(&self, i: usize) -> Vec<String> {
        let used = uses(&self.searches[i].text);
        self.searches[i]
            .missing
            .iter()
            .filter(|n| self.find(n).is_none() && used.iter().any(|u| same_keyword(&u.name, n)))
            .cloned()
            .collect()
    }

    /// Marks the saved searches that use the shortcut `name` as broken.
    fn mark_missing(&mut self, name: &str) {
        for s in &mut self.searches {
            if uses(&s.text).iter().any(|u| same_keyword(&u.name, name))
                && !s.missing.iter().any(|m| same_keyword(m, name))
            {
                s.missing.push(name.to_owned());
            }
        }
    }

    /// Checks a shortcut name for saved search `me` (`None`: a new one).
    fn check_name(&self, name: &str, me: Option<usize>) -> Result<(), String> {
        if let Some(problem) = shortcut_name_problem(name) {
            return Err(problem);
        }
        if is_filter(name) {
            return Err(format!(
                "{name}: is a search filter. Choose another keyword."
            ));
        }
        if let Some(j) = self.find(name)
            && Some(j) != me
        {
            return Err(format!(
                "Another saved search has the keyword {name}:. Choose another keyword."
            ));
        }
        Ok(())
    }

    /// Checks a whole list as it would be after a change: texts, and that
    /// no saved search leads back to itself or goes past the limits.
    fn check_all(&self) -> Result<(), String> {
        for s in &self.searches {
            let n = s.text.chars().count();
            if n == 0 || n > MAX_TEXT_CHARS {
                return Err(format!(
                    "A saved search is 1 to {MAX_TEXT_CHARS} characters."
                ));
            }
            // It may be put in the search box whole and sent as a search.
            if s.text.len() > MAX_QUERY_TEXT {
                return Err(format!(
                    "A saved search is at most {} KB; letters such as é take more \
                     than one byte.",
                    MAX_QUERY_TEXT / 1024
                ));
            }
        }
        for i in 0..self.searches.len() {
            if let Some(name) = &self.searches[i].shortcut {
                self.walk(i, &mut vec![name.clone()], &mut 0)?;
            }
        }
        Ok(())
    }

    /// Follows the shortcuts saved search `i` uses, with the chain so far.
    fn walk(&self, i: usize, chain: &mut Vec<String>, read: &mut usize) -> Result<(), String> {
        *read += self.searches[i].text.len();
        if *read > MAX_SHORTCUT_TEXT {
            return Err(format!(
                "{}: uses saved searches that contain more than {} KB of text. Use fewer or shorter ones.",
                chain[0],
                MAX_SHORTCUT_TEXT / 1024
            ));
        }
        for j in self.each_use(&self.searches[i].text) {
            let name = self.searches[j].shortcut.clone().unwrap_or_default();
            if let Some(at) = chain.iter().position(|c| same_keyword(c, &name)) {
                let mut shown: Vec<String> = chain[at..].iter().map(|c| format!("{c}:")).collect();
                shown.push(format!("{name}:"));
                return Err(format!(
                    "This saved search uses itself: {}. Remove one of these keywords from it.",
                    shown.join(" > ")
                ));
            }
            if chain.len() == MAX_DEPTH {
                return Err(format!(
                    "{}: uses saved searches that use others, more than {MAX_DEPTH} deep. Use fewer.",
                    chain[0]
                ));
            }
            chain.push(name);
            self.walk(j, chain, read)?;
            chain.pop();
        }
        Ok(())
    }

    /// Saves a new search. Returns its place in the list.
    pub fn add(&mut self, text: &str, shortcut: Option<&str>) -> Result<usize, String> {
        if self.searches.len() >= MAX_SAVED {
            return Err(format!(
                "There can be at most {MAX_SAVED} saved searches. Remove one to add another."
            ));
        }
        let shortcut = shortcut.map(str::trim).filter(|s| !s.is_empty());
        if let Some(n) = shortcut {
            self.check_name(n, None)?;
        }
        let mut next = self.clone();
        next.searches
            .push(SavedSearch::new(text, shortcut, self.keep_view));
        next.check_all()?;
        *self = next;
        Ok(self.searches.len() - 1)
    }

    /// Changes saved search `i`'s text and shortcut. A changed shortcut is
    /// changed in every saved search that uses it.
    pub fn change(&mut self, i: usize, text: &str, shortcut: Option<&str>) -> Result<(), String> {
        let shortcut = shortcut.map(str::trim).filter(|s| !s.is_empty());
        if let Some(n) = shortcut {
            self.check_name(n, Some(i))?;
        }
        let mut next = self.clone();
        if let (Some(old), Some(new)) = (self.searches[i].shortcut.as_deref(), shortcut)
            && old != new
        {
            for j in 0..next.searches.len() {
                if j != i {
                    next.searches[j].text = rename_in(&next.searches[j].text, old, new);
                }
            }
        }
        next.searches[i].text = text.to_owned();
        next.searches[i].shortcut = shortcut.map(str::to_owned);
        // A shortcut taken away: those that used it are broken, as when the
        // saved search is removed. Ask first with [`Saved::users_of`].
        if let (Some(old), None) = (self.searches[i].shortcut.as_deref(), shortcut) {
            next.mark_missing(old);
        }
        next.check_all()?;
        *self = next;
        Ok(())
    }

    /// Removes saved search `i`. Those that used it keep its name in their
    /// text and are marked broken. Ask first with [`Saved::users_of`].
    pub fn remove(&mut self, i: usize) {
        let gone = self.searches.remove(i);
        if let Some(name) = gone.shortcut {
            self.mark_missing(&name);
        }
    }

    /// The saved searches a search text needs, those they use counted, to
    /// send with it. Fails past the limits; the search is then not sent.
    pub fn for_search(&self, text: &str) -> Result<Vec<Shortcut>, String> {
        let mut seen = BTreeSet::new();
        // Saved text read, a saved search counted each time it is used, as
        // the search engine counts it.
        let mut read = 0usize;
        let mut todo = self.each_use(text);
        while let Some(i) = todo.pop() {
            read += self.searches[i].text.len();
            if read > MAX_SHORTCUT_TEXT {
                return Err(format!(
                    "The saved searches this search uses contain more than {} KB of text. Use fewer or shorter ones.",
                    MAX_SHORTCUT_TEXT / 1024
                ));
            }
            seen.insert(i);
            todo.extend(self.each_use(&self.searches[i].text));
        }
        if seen.len() > MAX_SHORTCUTS {
            return Err(format!(
                "This search uses more than {MAX_SHORTCUTS} saved searches. Use fewer."
            ));
        }
        Ok(seen
            .into_iter()
            .map(|i| Shortcut {
                name: self.searches[i].shortcut.clone().unwrap_or_default(),
                text: self.searches[i].text.clone(),
            })
            .collect())
    }

    /// The line under the search box: each saved search the text uses, with
    /// what it stands for. Empty when it uses none.
    pub fn explain(&self, text: &str) -> String {
        let Ok(list) = self.for_search(text) else {
            return String::new();
        };
        // In the order they appear: those typed first, then those inside.
        let mut order: Vec<usize> = Vec::new();
        let mut todo = self.used_by(text);
        todo.reverse();
        while let Some(i) = todo.pop() {
            if order.contains(&i) {
                continue;
            }
            order.push(i);
            let mut inner = self.used_by(&self.searches[i].text);
            inner.reverse();
            todo.extend(inner);
        }
        debug_assert_eq!(order.len(), list.len());
        order
            .iter()
            .map(|&i| {
                format!(
                    "{}: = {}",
                    self.searches[i].shortcut.as_deref().unwrap_or_default(),
                    self.searches[i].text
                )
            })
            .collect::<Vec<_>>()
            .join("   ")
    }

    /// The saved search that gives the view for a search text: the first
    /// one typed in it.
    pub fn view_owner(&self, text: &str) -> Option<usize> {
        self.used_by(text).first().copied()
    }

    /// The sort to show for `text`, if its first saved search keeps one.
    pub fn sort_for(&self, text: &str) -> Option<Sort> {
        let s = &self.searches[self.view_owner(text)?];
        s.keep_sort.then_some(s.sort).flatten()
    }

    /// The column widths to show for `text`, if its first saved search keeps
    /// them.
    pub fn columns_for(&self, text: &str) -> Option<columns::Widths> {
        let s = &self.searches[self.view_owner(text)?];
        s.keep_columns.then_some(s.columns).flatten()
    }

    /// The user set a sort while `text` was in the box: kept for its first
    /// saved search when it keeps its sort. Returns whether anything
    /// changed.
    pub fn remember_sort(&mut self, text: &str, sort: Sort) -> bool {
        let Some(i) = self.view_owner(text) else {
            return false;
        };
        let s = &mut self.searches[i];
        if !s.keep_sort || s.sort == Some(sort) {
            return false;
        }
        s.sort = Some(sort);
        true
    }

    /// As [`Saved::remember_sort`], for the column widths.
    pub fn remember_columns(&mut self, text: &str, widths: columns::Widths) -> bool {
        let Some(i) = self.view_owner(text) else {
            return false;
        };
        let s = &mut self.searches[i];
        if !s.keep_columns || s.columns == Some(widths) {
            return false;
        }
        s.columns = Some(widths);
        true
    }

    /// `ocr:` in a saved text is `ocrtext:`, unless a saved search has or
    /// had that name.
    fn name_ocrtext(&mut self) {
        const OLD: &str = "ocr";
        if self.find(OLD).is_some() {
            return;
        }
        for s in &mut self.searches {
            if !s.missing.iter().any(|name| same_keyword(name, OLD)) {
                s.text = rename_in(&s.text, OLD, "ocrtext");
            }
        }
    }

    /// Whether every value can be used. A shortcut named as a search filter
    /// can: the filter may be newer than the saved search.
    fn usable(&self) -> bool {
        self.searches.len() <= MAX_SAVED
            && self.searches.iter().all(|s| {
                s.columns.is_none_or(|c| columns::valid(&c))
                    && s.missing.iter().all(|m| shortcut_name_problem(m).is_none())
            })
            && self
                .searches
                .iter()
                .enumerate()
                .all(|(i, s)| match s.shortcut.as_deref() {
                    Some(n) => {
                        shortcut_name_problem(n).is_none()
                            && self.searches[..i]
                                .iter()
                                .filter_map(|s| s.shortcut.as_deref())
                                .all(|other| !same_keyword(other, n))
                    }
                    None => true,
                })
            && self.check_all().is_ok()
    }
}

/// `text` with every use of the shortcut `old` named `new`.
fn rename_in(text: &str, old: &str, new: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for u in uses(text) {
        if same_keyword(&u.name, old) {
            out.push_str(&text[last..u.at.start]);
            out.push_str(new);
            last = u.at.end;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// The file's place.
pub fn path() -> io::Result<PathBuf> {
    Ok(crate::folders::user_settings()?.join(FILE_NAME))
}

/// Reads the file; see [`user_file::load`].
pub fn load(path: &Path) -> Loaded<Saved> {
    let mut loaded = user_file::load(path, "The saved searches", Saved::usable);
    loaded.value.name_ocrtext();
    loaded
}

pub fn save(path: &Path, saved: &Saved) -> io::Result<()> {
    user_file::save(path, saved)
}

#[cfg(test)]
mod at_tests {
    use super::*;

    fn loaded(searches: &[(&str, Option<&str>)]) -> Vec<String> {
        let mut saved = Saved::default();
        let new = |(text, name): &(&str, Option<&str>)| SavedSearch::new(text, *name, false);
        saved.searches = searches.iter().map(new).collect();
        let name = format!("saved-ocr-{}-{}", std::process::id(), searches.len());
        let folder = std::env::temp_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(FILE_NAME);
        save(&path, &saved).unwrap();
        let read = load(&path);
        std::fs::remove_dir_all(&folder).unwrap();
        assert_eq!(read.problem, None);
        read.value.searches.into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn ocr_in_a_saved_search_is_read_as_ocrtext() {
        assert_eq!(
            loaded(&[
                ("OCR:invoice !ocr:\"b c\"|ocr: x", None),
                ("\"ocr:a\" myocr:b", None)
            ]),
            [
                "ocrtext:invoice !ocrtext:\"b c\"|ocrtext: x",
                "\"ocr:a\" myocr:b"
            ]
        );
        // A saved search of that name is meant.
        assert_eq!(
            loaded(&[("scan", Some("ocr")), ("ocr: a", None), ("b", None)]),
            ["scan", "ocr: a", "b"]
        );
    }

    #[test]
    fn a_text_is_saved_by_its_text_or_its_keyword() {
        let mut s = Saved::default();
        s.add("ext:mp3", Some("Music")).unwrap();
        s.add("a b", None).unwrap();
        assert_eq!(s.at(" ext:mp3 "), Some(0));
        assert_eq!(s.at("music: "), Some(0));
        assert_eq!(s.at("a b"), Some(1));
        for none in ["", "music", "music: x", "a", ":"] {
            assert_eq!(s.at(none), None, "{none:?}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_protocol::message::SortKey;

    fn music() -> Saved {
        let mut s = Saved::default();
        s.add(r#"audio:|video: in:"D:\Music""#, Some("music"))
            .unwrap();
        s.add("video:", Some("video2")).unwrap();
        s
    }

    fn names(u: Vec<Use>) -> Vec<String> {
        u.into_iter().map(|u| u.name).collect()
    }

    #[test]
    fn shortcuts_are_found_where_the_syntax_puts_them() {
        assert_eq!(names(uses("music:")), ["music"]);
        assert_eq!(names(uses("Music:enya")), ["Music"]);
        assert_eq!(names(uses("music:|video2:")), ["music", "video2"]);
        assert_eq!(names(uses("x|!music: y")), ["music"]);
        // Filters, quotes and words without a colon are not shortcuts.
        assert!(uses("audio: size:>1mb \"music:\" !\"music:\" music").is_empty());
        assert!(uses("a\"b music:\"").is_empty());
        assert_eq!(names(uses("in:\"D:\\a b\" music:")), ["music"]);
        let u = uses("a !music:x");
        assert_eq!(u[0].at, 3..8);
    }

    #[test]
    fn saving_checks_the_name() {
        let mut s = music();
        for bad in ["size", "IN", "a b", "a:", &"n".repeat(33), "MUSIC"] {
            assert!(s.add("x", Some(bad)).is_err(), "{bad}");
        }
        assert!(s.add("", None).is_err());
        assert!(s.add(&"x".repeat(MAX_TEXT_CHARS + 1), None).is_err());
        // 4,096 characters and 4 KB: what the search box can send.
        assert!(s.add(&"é".repeat(MAX_TEXT_CHARS), None).is_err());
        assert!(s.add(&"é".repeat(MAX_TEXT_CHARS / 2), None).is_ok());
        assert!(s.add("x", Some(&"n".repeat(32))).is_ok());
        assert!(s.add("x", Some("  ")).is_ok(), "blank: no shortcut");
        assert_eq!(s.searches.last().unwrap().shortcut, None);
    }

    #[test]
    fn a_keyword_may_be_in_any_alphabet() {
        let mut s = Saved::default();
        for good in ["reçus", "recus", "Forêt", "письма", "写真", "r&d", "a!b"] {
            s.add("x", Some(good))
                .unwrap_or_else(|e| panic!("{good}: {e}"));
        }
        // As long in every alphabet.
        s.add("x", Some(&"写".repeat(32))).unwrap();
        // Upper and lower case are the same, accents are not.
        assert_eq!(s.find("REÇUS"), Some(0));
        assert_eq!(s.find("Recus"), Some(1));
        assert!(s.add("x", Some("ПИСЬМА")).unwrap_err().contains("Another"));
        // Used in others, sent with a search, renamed.
        s.add("Reçus: 2026", Some("both")).unwrap();
        assert_eq!(s.for_search("both:").unwrap().len(), 2);
        s.change(0, "x", Some("forêts")).unwrap();
        assert_eq!(s.searches.last().unwrap().text, "forêts: 2026");
        assert!(s.usable());
    }

    #[test]
    fn a_refused_keyword_says_what_is_wrong_with_it() {
        let mut s = Saved::default();
        for (bad, says) in [
            ("my receipts", "A keyword can't contain a space."),
            ("a:b", "The character : is not allowed in a keyword."),
            ("a|b", "The character | is not allowed in a keyword."),
            ("a\"b", "The character \" is not allowed in a keyword."),
            ("!a", "A keyword can't start with an exclamation mark."),
            (
                "a\u{200b}b",
                "A keyword can't contain invisible characters.",
            ),
            (&"č".repeat(33), "A keyword can have at most 32 characters."),
        ] {
            assert_eq!(s.add("x", Some(bad)).unwrap_err(), says);
        }
    }

    #[test]
    fn at_most_500() {
        let mut s = Saved::default();
        for i in 0..MAX_SAVED {
            s.add(&format!("x{i}"), None).unwrap();
        }
        assert!(s.add("one more", None).is_err());
    }

    #[test]
    fn a_loop_is_refused_with_its_chain() {
        let mut s = music();
        s.add("music: b:", Some("a")).unwrap();
        s.add("x", Some("b")).unwrap();
        let b = s.find("b").unwrap();
        let e = s.change(b, "A:", Some("b")).unwrap_err();
        assert!(
            e.contains("b: > a: > b:") || e.contains("a: > b: > a:"),
            "{e}"
        );
        assert_eq!(s.searches[b].text, "x", "nothing changed");
        let e = s.add("self:", Some("self")).unwrap_err();
        assert!(e.contains("self: > self:"), "{e}");
    }

    #[test]
    fn the_depth_and_text_limits() {
        let mut s = Saved::default();
        s.add("x", Some("s16")).unwrap();
        for i in (1..16).rev() {
            s.add(&format!("s{}:", i + 1), Some(&format!("s{i}")))
                .unwrap();
        }
        // s1 > ... > s16: 16 deep. One more is refused.
        assert!(s.add("s1:", Some("s0")).is_err());

        let mut s = Saved::default();
        s.add(&"x".repeat(4000), Some("big")).unwrap();
        s.add("big: big:", Some("two")).unwrap();
        s.add("two: two:", Some("four")).unwrap();
        let e = s.add("four: four:", Some("eight")).unwrap_err();
        assert!(e.contains("16 KB"), "{e}");
    }

    #[test]
    fn what_a_search_sends_and_shows() {
        let mut s = music();
        s.add("music: video2:", Some("musicvideo")).unwrap();
        let sent = s.for_search("musicvideo: enya").unwrap();
        let mut got: Vec<&str> = sent.iter().map(|x| x.name.as_str()).collect();
        got.sort();
        assert_eq!(got, ["music", "musicvideo", "video2"]);
        assert!(s.for_search("plain words").unwrap().is_empty());
        assert!(s.for_search("\"music:\"").unwrap().is_empty());
        assert_eq!(
            s.explain("MUSIC:enya"),
            r#"music: = audio:|video: in:"D:\Music""#
        );
        assert_eq!(
            s.explain("musicvideo:"),
            "musicvideo: = music: video2:   music: = audio:|video: in:\"D:\\Music\"   video2: = video:"
        );
        assert_eq!(s.explain("nothing"), "");
    }

    #[test]
    fn a_change_shows_in_every_search_that_uses_it() {
        let mut s = music();
        s.add("music: video2:", Some("musicvideo")).unwrap();
        let m = s.find("music").unwrap();
        s.change(m, "audio:", Some("music")).unwrap();
        let sent = s.for_search("musicvideo:").unwrap();
        assert!(sent.iter().any(|x| x.name == "music" && x.text == "audio:"));
        assert_eq!(
            s.uses_of(s.find("musicvideo").unwrap()),
            ["music", "video2"]
        );
    }

    #[test]
    fn renaming_renames_it_where_it_is_used() {
        let mut s = music();
        s.add("!MUSIC:enya \"music:\" x|music:", Some("mv"))
            .unwrap();
        let m = s.find("music").unwrap();
        s.change(m, &s.searches[m].text.clone(), Some("songs"))
            .unwrap();
        let mv = s.find("mv").unwrap();
        assert_eq!(s.searches[mv].text, "!songs:enya \"music:\" x|songs:");
        assert_eq!(s.find("music"), None);
    }

    #[test]
    fn removing_names_the_users_and_marks_them_broken() {
        let mut s = music();
        s.add("music: video2:", Some("musicvideo")).unwrap();
        let m = s.find("music").unwrap();
        let users: Vec<_> = s
            .users_of(m)
            .into_iter()
            .map(|i| s.searches[i].shortcut.clone().unwrap())
            .collect();
        assert_eq!(users, ["musicvideo"]);
        s.remove(m);
        let mv = s.find("musicvideo").unwrap();
        assert_eq!(s.broken(mv), ["music"]);
        // `music:` is now plain text: nothing to send for it.
        let sent = s.for_search("musicvideo:").unwrap();
        assert!(!sent.iter().any(|x| x.name == "music"));
        // Saved again under that name: no longer broken.
        s.add("audio:", Some("Music")).unwrap();
        assert!(s.broken(mv).is_empty());
    }

    #[test]
    fn the_first_shortcut_keeps_the_view() {
        let mut s = music();
        s.keep_view = false;
        s.add("x", Some("plain")).unwrap();
        let sort = Sort {
            key: SortKey::Size,
            descending: true,
        };
        let m = s.find("music").unwrap();
        let v = s.find("video2").unwrap();
        // Newly saved searches start with the general tick.
        assert!(s.searches[m].keep_sort && s.searches[m].keep_columns);
        assert!(!s.searches[s.find("plain").unwrap()].keep_sort);
        // `music: enya` uses music.
        assert!(s.remember_sort("music: enya", sort));
        assert_eq!(s.sort_for("music:"), Some(sort));
        // Unticked: not kept.
        assert!(!s.remember_sort("plain:", sort));
        assert_eq!(s.sort_for("plain:"), None);
        // Two shortcuts: the first gives and keeps.
        s.searches[v].sort = Some(Sort {
            key: SortKey::Name,
            descending: false,
        });
        assert_eq!(s.sort_for("music: video2:"), Some(sort));
        let other = Sort {
            key: SortKey::Modified,
            descending: false,
        };
        assert!(s.remember_sort("music: video2:", other));
        assert_eq!(s.searches[m].sort, Some(other));
        assert_eq!(s.searches[v].sort.unwrap().key, SortKey::Name);
        // Columns alike.
        let w = [0.3, 0.1, 0.2, 0.1, 0.2, 0.1];
        assert!(s.remember_columns("music:", w));
        assert_eq!(s.columns_for("music: x"), Some(w));
        assert_eq!(s.columns_for("nothing"), None);
        // A nested saved search's own values win.
        s.keep_view = true;
        s.add("music: video2:", Some("mv")).unwrap();
        assert_eq!(s.sort_for("mv:"), None);
        assert!(s.remember_sort("mv:", sort));
        assert_eq!(s.sort_for("mv:"), Some(sort));
        assert_eq!(s.searches[m].sort, Some(other));
    }

    fn folder(name: &str) -> PathBuf {
        let base = test_folders::small();
        let p = base.join("unit").join("ui-tray").join(name);
        let _ = std::fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn the_file_round_trips() {
        let p = folder("saved-searches").join(FILE_NAME);
        let missing = load(&p);
        assert_eq!(missing.value, Saved::default());
        assert!(missing.problem.is_none());
        let mut s = music();
        s.remember_sort(
            "music:",
            Sort {
                key: SortKey::Size,
                descending: true,
            },
        );
        s.remember_columns("music:", [0.3, 0.1, 0.2, 0.1, 0.2, 0.1]);
        s.add("music: video2:", Some("mv")).unwrap();
        s.remove(s.find("video2").unwrap());
        save(&p, &s).unwrap();
        let l = load(&p);
        assert!(l.problem.is_none());
        assert_eq!(l.value, s);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn widths_kept_for_fewer_columns_are_dropped_and_the_search_stays() {
        let p = folder("saved-widths").join(FILE_NAME);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let text = "[[search]]\ntext = \"x\"\nshortcut = \"a\"\nkeep_columns = true\n\
                    columns = [0.4, 0.3, 0.1, 0.2]\n";
        std::fs::write(&p, text).unwrap();
        let l = load(&p);
        assert_eq!(l.problem, None);
        assert_eq!(l.value.searches[0].text, "x");
        assert!(l.value.searches[0].keep_columns);
        assert_eq!(l.value.columns_for("a:"), None);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn a_broken_file_is_kept_as_bad() {
        let dir = folder("saved-bad");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE_NAME);
        for text in [
            "[[search]",
            "[[search]]\ntext = \"\"\n",
            "[[search]]\ntext = \"x\"\nshortcut = \"a b\"\n",
            "[[search]]\ntext = \"x\"\nshortcut = \"a\"\n[[search]]\ntext = \"y\"\nshortcut = \"A\"\n",
            "[[search]]\ntext = \"a:\"\nshortcut = \"a\"\n",
            "[[search]]\ntext = \"x\"\ncolumns = [0.9, 0.9, 0.9, 0.9, 0.9, 0.9]\n",
            "[[search]]\ntext = \"x\"\ncolumns = \"x\"\n",
            "unknown = 1\n",
        ] {
            std::fs::write(&p, text).unwrap();
            let l = load(&p);
            assert_eq!(l.value, Saved::default(), "{text}");
            assert!(l.problem.as_deref().unwrap().contains(".bad"), "{text}");
            assert!(!p.exists());
            let kept = p.with_extension("toml.bad");
            assert_eq!(std::fs::read_to_string(&kept).unwrap(), text);
            std::fs::remove_file(kept).unwrap();
            assert!(l.writable);
        }
        // Not text at all: kept aside too.
        std::fs::write(&p, [0xff, 0xfe, 0x00, b'x']).unwrap();
        let l = load(&p);
        assert!(l.problem.as_deref().unwrap().contains(".bad"));
        assert!(!p.exists());
        assert_eq!(
            std::fs::read(p.with_extension("toml.bad")).unwrap(),
            [0xff, 0xfe, 0x00, b'x']
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A new version's filter may have the name of a keyword chosen before.
    #[test]
    fn a_keyword_that_became_a_filter_keeps_the_list() {
        let dir = folder("saved-filter");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(FILE_NAME);
        std::fs::write(
            &p,
            "[[search]]\ntext = \"x\"\nshortcut = \"size\"\n[[search]]\ntext = \"y\"\nshortcut = \"b\"\n",
        )
        .unwrap();
        let l = load(&p);
        assert!(l.problem.is_none());
        let s = l.value;
        assert_eq!(s.searches.len(), 2);
        assert_eq!(s.searches[0].taken(), Some("size"));
        assert_eq!(s.searches[1].taken(), None);
        // `size:` is the filter, not this saved search.
        assert_eq!(s.at("size:"), None);
        assert!(s.for_search("size:>1").unwrap().is_empty());
        assert_eq!(s.find("b"), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_a_used_shortcut_marks_its_users_broken() {
        let mut s = music();
        s.add("music: video2:", Some("mv")).unwrap();
        let m = s.find("music").unwrap();
        let text = s.searches[m].text.clone();
        s.change(m, &text, None).unwrap();
        let mv = s.find("mv").unwrap();
        assert_eq!(s.broken(mv), ["music"]);
        // No longer used: no longer broken.
        s.change(mv, "video2:", Some("mv")).unwrap();
        assert!(s.broken(mv).is_empty());
    }

    #[test]
    fn a_saved_search_used_often_counts_each_time() {
        let mut s = Saved::default();
        s.add(&"x".repeat(4000), Some("big")).unwrap();
        assert!(s.for_search("big: big: big: big:").is_ok());
        let e = s.for_search("big: big: big: big: big:").unwrap_err();
        assert!(e.contains("16 KB"), "{e}");
        assert_eq!(s.explain("big: big: big: big: big:"), "");
    }

    #[test]
    fn a_value_after_a_shortcut_may_be_a_shortcut() {
        assert_eq!(names(uses("music:video2:")), ["music", "video2"]);
        assert_eq!(names(uses("!music:enya")), ["music"]);
        // A quote before the colon: plain text, as for the search engine.
        assert!(uses("mu\"sic:\"").is_empty());
        let s = music();
        assert_eq!(s.for_search("music:video2:").unwrap().len(), 2);
    }

    #[test]
    fn a_kept_pane_tick_in_the_file_is_read_and_not_written() {
        let text = "[[search]]\ntext = \"a b\"\nkeep_sort = true\nkeep_panes = true\n";
        let saved: Saved = toml::from_str(text).unwrap();
        assert_eq!(saved.searches[0].text, "a b");
        assert!(saved.searches[0].keep_sort);
        assert!(!toml::to_string(&saved).unwrap().contains("keep_panes"));
    }
}
