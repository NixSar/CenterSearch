//! Reads the search term into a query.

use std::fmt;

use index_store::fold::{composed, fold};
use memchr::memmem::Finder;
use regex::Regex;

/// The time now and the local time zone's rules, for `today` and dates.
#[derive(Clone, Copy)]
pub struct Clock<'a> {
    /// Seconds since 1970-01-01 00:00 UTC.
    pub now: i64,
    /// Seconds to add to a moment in UTC to get the local time at that
    /// moment, by the time zone rules for that date (so summer and winter
    /// each get their own). The service passes the rules it read once for
    /// the search (`localtime::Zone`), so every date in one search term
    /// uses the same rules; this crate never asks the system itself.
    pub offset_at: &'a dyn Fn(i64) -> i64,
}

/// A word that could not be read, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub word: String,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.word, self.message)
    }
}

impl std::error::Error for ParseError {}

/// One test of an entry.
#[derive(Debug)]
pub(crate) enum Test {
    /// Text anywhere in the name, or in the full path when `path`.
    Text {
        finder: Box<Finder<'static>>,
        case: bool,
        path: bool,
        /// The text as typed, and whether part of it was in quotes: what
        /// a search in the text of files goes by.
        raw: String,
        quoted: bool,
    },
    /// The whole name, or the whole path when `path`, against `*` and `?`.
    Wild {
        pattern: Vec<char>,
        case: bool,
        path: bool,
    },
    Regex(Box<Regex>),
    /// Lower-case extensions without the dot. Files only.
    Ext(Vec<String>),
    /// Size from `.0` to `.1`, both included. Files only.
    Size(u64, u64),
    Modified(i64, i64),
    Created(i64, i64),
    /// Lower-case folder path ending in a separator: entries anywhere
    /// below it.
    Below(Vec<u8>),
    /// Lower-case folder path ending in a separator: entries directly in
    /// it.
    Parent(Vec<u8>),
    /// Each attribute marked true must be set.
    Attributes {
        dir: bool,
        hidden: bool,
        system: bool,
    },
    Files,
    Folders,
    /// Both tests must match (`file:word`, `folder:word`).
    Both(Box<Test>, Box<Test>),
    /// Neither hidden nor system.
    Visible,
    /// `content:`, `ocrtext:` or `doctext:`; no text: any text will do. Only while a search term is
    /// read: then it is [`Self::InText`].
    Inside(TextTerm),
    /// Files of the set with this number, of [`Query::in_text`].
    InText(usize),
    /// A saved search used by its shortcut: all its groups must match. The
    /// first groups test its plain words, which are also kept as words.
    Saved(Vec<Group>, Vec<String>, Vec<Vec<TextTerm>>),
}

impl Test {
    pub(crate) fn needs_path(&self) -> bool {
        match self {
            Self::Text { path, .. } | Self::Wild { path, .. } => *path,
            Self::Parent(_) | Self::Inside(_) | Self::InText(_) => true,
            Self::Both(a, b) => a.needs_path() || b.needs_path(),
            Self::Saved(groups, ..) => groups
                .iter()
                .any(|g| g.0.iter().any(|a| a.test.needs_path())),
            // Listed one by one, so a new test must say what it needs.
            // Answered by the index's folder order.
            Self::Below(_)
            | Self::Regex(_)
            | Self::Ext(_)
            | Self::Size(..)
            | Self::Modified(..)
            | Self::Created(..)
            | Self::Attributes { .. }
            | Self::Files
            | Self::Folders
            | Self::Visible => false,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Alt {
    pub test: Test,
    pub negate: bool,
}

/// One or more alternatives, joined by `|`; one must match.
#[derive(Debug)]
pub(crate) struct Group(pub Vec<Alt>);

/// One piece of text looked for in the text read from a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextTerm {
    /// As typed, without its quotes.
    pub text: String,
    /// In quotes: accents count.
    pub quoted: bool,
    /// From `case:`: upper and lower case count.
    pub case: bool,
    /// From `!`: the text must not be there.
    pub negate: bool,
    /// From `ocrtext:`: only in text read by OCR.
    pub ocr: bool,
    /// From `doctext:`: only in the text of documents.
    pub document: bool,
}

/// What is asked of the text read from a file: groups that must all hold,
/// each one or more alternatives. None: any text will do.
pub type InText = Vec<Vec<TextTerm>>;

impl Test {
    /// Text looked for in the name, or inside files.
    fn term(&self, negate: bool) -> Option<TextTerm> {
        match self {
            Self::Text {
                case,
                path: false,
                raw,
                quoted,
                ..
            } => Some(TextTerm {
                text: raw.clone(),
                quoted: *quoted,
                case: *case,
                negate,
                ocr: false,
                document: false,
            }),
            Self::Inside(term) => Some(TextTerm {
                negate,
                ..term.clone()
            }),
            _ => None,
        }
    }
}

/// Turns `content:`, `ocrtext:` and `doctext:` into sets of files.
struct Sets {
    /// Plain words too are asked of the text only.
    only: bool,
    /// Inside a negated saved search.
    negated: bool,
    sets: Vec<InText>,
    /// What a file is found by, to be marked in its text.
    pieces: Vec<TextTerm>,
}

impl Sets {
    /// Whether one of them that is not negated is in the groups.
    fn asked(groups: &[Group]) -> bool {
        groups.iter().flat_map(|g| &g.0).any(|a| {
            !a.negate
                && match &a.test {
                    Test::Inside(_) => true,
                    Test::Saved(groups, ..) => Self::asked(groups),
                    _ => false,
                }
        })
    }

    fn any(groups: &[Group]) -> bool {
        groups.iter().flat_map(|g| &g.0).any(|a| match &a.test {
            Test::Inside(_) => true,
            Test::Saved(groups, ..) => Self::any(groups),
            _ => false,
        })
    }

    /// The files whose text holds all of `asked`.
    fn add(&mut self, asked: InText) -> Test {
        self.sets.push(asked);
        Test::InText(self.sets.len() - 1)
    }

    /// A term as a set of its own.
    fn one(&mut self, term: TextTerm) -> Alt {
        let negate = term.negate;
        self.mark(&term);
        let asked = if term.is_any() {
            Vec::new()
        } else {
            vec![vec![TextTerm {
                negate: false,
                ..term
            }]]
        };
        Alt {
            test: self.add(asked),
            negate,
        }
    }

    fn mark(&mut self, term: &TextTerm) {
        if !self.negated && !term.negate && !term.is_blank() {
            self.pieces.push(term.clone());
        }
    }

    /// `text` is what the groups that only hold text ask.
    fn groups(&mut self, groups: Vec<Group>, text: InText) -> Vec<Group> {
        if !self.only {
            let alts = |g: Group| Group(g.0.into_iter().map(|a| self.alt(a)).collect());
            return groups.into_iter().map(alts).collect();
        }
        let mut text = text;
        let mut other = Vec::new();
        for g in groups {
            // Those are in `text`.
            if g.is_text() {
                continue;
            }
            match g.0.iter().map(|a| a.test.term(a.negate)).collect() {
                Some(terms) => text.push(terms),
                None => other.push(Group(g.0.into_iter().map(|a| self.alt(a)).collect())),
            }
        }
        // A file must have text when some group is all things to find in
        // it: then everything asked of the text is one set, looked up at
        // once. If not, a file without text may pass what is negated.
        let mut out = if text.iter().any(|g| g.iter().all(|t| !t.negate)) {
            for term in text.iter().flatten() {
                self.mark(term);
            }
            // `content:` alone holds for every file with text, `!content:`
            // for none.
            text.retain(|g| !g.iter().any(|t| t.is_any() && !t.negate));
            for g in &mut text {
                g.retain(|t| !t.is_any());
            }
            let test = self.add(text);
            let negate = false;
            vec![Group(vec![Alt { test, negate }])]
        } else {
            let alts = |g: Vec<TextTerm>| Group(g.into_iter().map(|t| self.one(t)).collect());
            text.into_iter().map(alts).collect()
        };
        out.extend(other);
        out
    }

    fn alt(&mut self, alt: Alt) -> Alt {
        let Alt { test, negate } = alt;
        if (self.only || matches!(test, Test::Inside(_)))
            && let Some(term) = test.term(negate)
        {
            return self.one(term);
        }
        let Test::Saved(groups, words, text) = test else {
            return Alt { test, negate };
        };
        // Negated too, it finds what it finds on its own.
        let outside = (self.only, self.negated);
        self.only |= Self::asked(&groups);
        self.negated |= negate;
        // The groups of its words are asked in `text` too.
        let skip = if self.only { words.len() } else { 0 };
        let groups = groups.into_iter().skip(skip).collect();
        let groups = self.groups(groups, text);
        (self.only, self.negated) = outside;
        Alt {
            test: Test::Saved(groups, Vec::new(), Vec::new()),
            negate,
        }
    }
}

impl TextTerm {
    /// Nothing is looked for: any text will do.
    pub fn is_blank(&self) -> bool {
        self.text.is_empty() && !self.quoted
    }

    /// `content:` with nothing after it.
    fn is_any(&self) -> bool {
        self.is_blank() && !self.ocr && !self.document
    }
}

impl Group {
    /// The group as text terms, when it only asks for text in the name.
    fn text_terms(&self) -> Option<Vec<TextTerm>> {
        self.0
            .iter()
            .map(|a| match &a.test {
                Test::Inside(_) => None,
                test => test.term(a.negate),
            })
            .collect()
    }

    /// Whether the group only asks for text in the name: in the text of
    /// a file the same is asked of that text. A group that nothing
    /// passes is not one.
    pub(crate) fn is_text(&self) -> bool {
        !self.0.is_empty()
            && self
                .0
                .iter()
                .all(|a| matches!(a.test, Test::Text { path: false, .. }))
    }
}

/// A search term, read.
#[derive(Debug, Default)]
pub struct Query {
    /// What the search term asks of the text read from a file: groups
    /// that must all match, each one or more alternatives.
    pub(crate) text: Vec<Vec<TextTerm>>,
    /// Plain words that must all appear in the name, case ignored: handed
    /// to the index's fast name search.
    pub(crate) words: Vec<String>,
    /// Everything else: groups that must all match.
    pub(crate) groups: Vec<Group>,
    /// What `content:`, `ocrtext:` and `doctext:` look for: the files that hold each are given to the
    /// search as sets, in this order.
    pub(crate) in_text: Vec<InText>,
    /// Names are not looked at: `content:`, `ocrtext:` or `doctext:` is in the search term.
    pub(crate) text_only: bool,
}

impl Query {
    /// The sets of files the search needs ([`crate::TextFound::with_sets`]);
    /// without them a search that has any finds nothing.
    pub fn in_text(&self) -> &[InText] {
        &self.in_text
    }

    /// Whether files are found by their text only: all of it is asked in
    /// [`Self::in_text`], and [`Self::text_terms`] only names the pieces.
    pub fn is_text_only(&self) -> bool {
        self.text_only
    }

    /// Turns `content:`, `ocrtext:` and `doctext:` into the sets of files they ask for.
    fn settle_text(&mut self) {
        if !Sets::any(&self.groups) {
            return;
        }
        let only = Sets::asked(&self.groups);
        let mut sets = Sets {
            only,
            negated: false,
            sets: Vec::new(),
            pieces: Vec::new(),
        };
        let groups = std::mem::take(&mut self.groups);
        if only {
            self.words.clear();
            let text = std::mem::take(&mut self.text);
            self.groups = sets.groups(groups, text);
            let pieces = std::mem::take(&mut sets.pieces);
            self.text = pieces.into_iter().map(|t| vec![t]).collect();
        } else {
            self.groups = sets.groups(groups, Vec::new());
        }
        (self.in_text, self.text_only) = (sets.sets, only);
    }

    /// Whether this query matches every entry.
    pub fn is_everything(&self) -> bool {
        self.words.is_empty() && self.groups.is_empty()
    }

    /// What to look for in the text read from files; none when the search
    /// term asks for no text that must be there.
    pub fn text_terms(&self) -> Option<&[Vec<TextTerm>]> {
        self.text
            .iter()
            .any(|g| g.iter().all(|t| !t.negate))
            .then_some(self.text.as_slice())
    }

    fn require(&mut self, test: Test) {
        self.groups.push(Group(vec![Alt {
            test,
            negate: false,
        }]));
    }

    /// Files with one of these extensions (without the dot, case ignored).
    pub fn require_extensions<S: AsRef<str>>(&mut self, list: &[S]) {
        let list = list
            .iter()
            .map(|e| {
                String::from_utf8_lossy(&fold(e.as_ref().trim_start_matches('.'))).into_owned()
            })
            .collect();
        self.require(Test::Ext(list));
    }

    /// Files from `lo` to `hi` bytes, both included.
    pub fn require_size(&mut self, lo: u64, hi: u64) {
        self.require(Test::Size(lo, hi));
    }

    /// Modified from `from` up to, not including, `until` (seconds since
    /// 1970 UTC).
    pub fn require_modified(&mut self, from: i64, until: i64) {
        self.require(Test::Modified(from, until));
    }

    /// Neither hidden nor system.
    pub fn require_visible(&mut self) {
        self.require(Test::Visible);
    }

    /// Matches nothing.
    pub fn require_nothing(&mut self) {
        self.groups.push(Group(Vec::new()));
    }
}

#[derive(Debug)]
enum Token {
    /// `quoted`: some part was in quotes, so the word has no wildcards.
    /// `literal`: the word starts with a quote, or with `!` and a quote,
    /// so filter keywords in it are plain text; `not` is that leading `!`,
    /// which is removed from `text`. `named`: no quote came before the
    /// first colon, so the part before it may be a shortcut name.
    Word {
        text: String,
        quoted: bool,
        literal: bool,
        not: bool,
        named: bool,
    },
    Or,
}

/// The state of the word being read.
#[derive(Default)]
struct WordState {
    text: String,
    quoted: bool,
    literal: bool,
    not: bool,
    /// A quote came before the first colon.
    quote_before_colon: bool,
}

impl WordState {
    fn end(&mut self, out: &mut Vec<Token>) {
        let w = std::mem::take(self);
        if !w.text.is_empty() || w.quoted {
            out.push(Token::Word {
                text: w.text,
                quoted: w.quoted,
                literal: w.literal,
                not: w.not,
                named: !w.quote_before_colon,
            });
        }
    }
}

/// Splits at spaces and `|`, outside quotes. Quotes are removed; a quote
/// left open runs to the end of the search term.
fn tokens(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut w = WordState::default();
    let mut in_quote = false;
    for c in text.chars() {
        match c {
            '"' => {
                if !w.quoted && (w.text.is_empty() || w.text == "!") {
                    w.literal = true;
                    w.not = w.text == "!";
                    w.text.clear();
                }
                if !w.text.contains(':') {
                    w.quote_before_colon = true;
                }
                in_quote = !in_quote;
                w.quoted = true;
            }
            c if in_quote => w.text.push(c),
            '|' => {
                w.end(&mut out);
                out.push(Token::Or);
            }
            c if c.is_whitespace() => w.end(&mut out),
            c => w.text.push(c),
        }
    }
    w.end(&mut out);
    out
}

/// Most saved searches inside one another.
pub const SHORTCUT_DEPTH: usize = 16;
/// Most saved text read for one search term, counting a saved search each
/// time it is used.
pub const SHORTCUT_TEXT: usize = 16 * 1024;

/// Whether two keywords of saved searches are the same: upper and lower
/// case match each other in every alphabet.
pub fn same_keyword(a: &str, b: &str) -> bool {
    let lower = |s| str::chars(s).flat_map(char::to_lowercase);
    lower(a).eq(lower(b))
}

/// The saved searches a search term may use, and how far it has got.
struct Shortcuts<'s> {
    /// (shortcut name, saved text); names compared with case ignored.
    list: &'s [(&'s str, &'s str)],
    /// The saved searches being read, outermost first.
    stack: Vec<&'s str>,
    /// Saved text read so far.
    read: usize,
    /// The shortcut as typed in the search box that is being read, named
    /// by errors about loops and limits.
    top: String,
}

impl<'s> Shortcuts<'s> {
    fn find(&self, name: &str) -> Option<(&'s str, &'s str)> {
        self.list
            .iter()
            .find(|(n, _)| !n.is_empty() && same_keyword(n, name))
            .copied()
    }

    fn refuse(&self, message: String) -> ParseError {
        ParseError {
            word: self.top.clone(),
            message,
        }
    }
}

/// Reads the search term. Fails on a filter with a value it cannot read,
/// naming that word.
pub fn parse(text: &str, clock: &Clock) -> Result<Query, ParseError> {
    parse_with_shortcuts(text, &[], clock)
}

/// Reads the search term with the user's saved searches: `name:` where a
/// word or a `|` alternative starts (after an optional `!`), outside
/// quotes, stands for the saved search `name` as one unit. More text right
/// after the colon is a word of its own (`name:x` is `name: x`). Filter
/// keywords stay filters; an unknown name is plain text. Fails on a loop,
/// on more than [`SHORTCUT_DEPTH`] saved searches inside one another, and
/// on more than [`SHORTCUT_TEXT`] bytes of saved text.
pub fn parse_with_shortcuts(
    text: &str,
    shortcuts: &[(&str, &str)],
    clock: &Clock,
) -> Result<Query, ParseError> {
    let mut s = Shortcuts {
        list: shortcuts,
        stack: Vec::new(),
        read: 0,
        top: String::new(),
    };
    let mut query = read(text, &mut s, clock)?;
    query.settle_text();
    Ok(query)
}

/// Splits `name:value` with a saved search `name` into `name:` and the
/// word `value`. Other words are left as they are.
fn split_shortcuts(tokens: Vec<Token>, s: &Shortcuts) -> Vec<Token> {
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        if let Token::Word {
            text,
            quoted,
            literal: false,
            not,
            named: true,
        } = &t
        {
            let rest = text.strip_prefix('!').unwrap_or(text);
            if let Some((name, value)) = rest.split_once(':')
                && !value.is_empty()
                && crate::filters::find(name).is_none()
                && s.find(name).is_some()
            {
                let bang = if rest.len() < text.len() { "!" } else { "" };
                out.push(Token::Word {
                    text: format!("{bang}{name}:"),
                    quoted: false,
                    literal: false,
                    not: *not,
                    named: true,
                });
                out.push(Token::Word {
                    text: value.to_owned(),
                    quoted: *quoted,
                    literal: false,
                    not: false,
                    named: !*quoted,
                });
                continue;
            }
        }
        out.push(t);
    }
    out
}

/// The test for the saved search `name` (as saved) with its `text`.
fn saved<'s>(
    name: &'s str,
    text: &'s str,
    s: &mut Shortcuts<'s>,
    clock: &Clock,
) -> Result<Test, ParseError> {
    if let Some(at) = s.stack.iter().position(|n| same_keyword(n, name)) {
        let chain: Vec<String> = s.stack[at..]
            .iter()
            .chain(std::iter::once(&name))
            .map(|n| format!("{n}:"))
            .collect();
        return Err(s.refuse(format!(
            "this saved search leads back to itself: {}",
            chain.join(" > ")
        )));
    }
    if s.stack.len() == SHORTCUT_DEPTH {
        return Err(s.refuse(format!(
            "saved searches are nested more than {SHORTCUT_DEPTH} deep"
        )));
    }
    s.read += text.len();
    if s.read > SHORTCUT_TEXT {
        return Err(s.refuse(format!(
            "the saved searches used hold more than {} KB of text",
            SHORTCUT_TEXT / 1024
        )));
    }
    s.stack.push(name);
    let inner = read(text, s, clock);
    s.stack.pop();
    let inner = inner?;
    // Words the index would search fast become tests of their own here,
    // first, and are kept as words too: a saved search that stands alone
    // in a group is put back as its words and groups.
    let mut groups: Vec<Group> = inner
        .words
        .iter()
        .map(|w| {
            Group(vec![Alt {
                test: plain(w, true, false, false),
                negate: false,
            }])
        })
        .collect();
    groups.extend(inner.groups);
    Ok(Test::Saved(groups, inner.words, inner.text))
}

fn read(text: &str, s: &mut Shortcuts, clock: &Clock) -> Result<Query, ParseError> {
    let mut q = Query::default();
    // Alternatives of the group being built, with whether a `|` is waiting
    // to join the next word to them.
    let mut group: Vec<Alt> = Vec::new();
    let mut joining = false;
    let mut groups: Vec<Vec<Alt>> = Vec::new();
    let mut fast: Vec<Option<String>> = Vec::new();

    for token in split_shortcuts(tokens(text), s) {
        match token {
            Token::Or => {
                if !group.is_empty() {
                    joining = true;
                }
            }
            Token::Word {
                text,
                quoted,
                literal,
                not,
                named,
            } => {
                let Some((alts, plain)) =
                    word(&text, quoted, literal.then_some(not), named, s, clock)?
                else {
                    continue;
                };
                if joining {
                    group.extend(alts);
                    // A group of several alternatives is never fast.
                    if let Some(last) = fast.last_mut() {
                        *last = None;
                    }
                    joining = false;
                } else {
                    if !group.is_empty() {
                        groups.push(std::mem::take(&mut group));
                    }
                    group = alts;
                    fast.push(plain);
                }
            }
        }
    }
    if !group.is_empty() {
        groups.push(group);
    }
    debug_assert_eq!(groups.len(), fast.len());
    for (mut g, plain) in groups.into_iter().zip(fast) {
        // A saved search on its own, not negated: its words and groups join
        // this search's, so its words go to the fast name search.
        if g.len() == 1
            && !g[0].negate
            && matches!(g[0].test, Test::Saved(..))
            && let Some(Alt {
                test: Test::Saved(inner, words, text),
                ..
            }) = g.pop()
        {
            let n = words.len();
            q.words.extend(words);
            q.groups.extend(inner.into_iter().skip(n));
            q.text.extend(text);
            continue;
        }
        let g = Group(g);
        if let Some(terms) = g.text_terms() {
            q.text.push(terms);
        }
        let g = g.0;
        match plain {
            Some(w) if g.len() == 1 => q.words.push(w),
            _ => q.groups.push(Group(g)),
        }
    }
    Ok(q)
}

/// The tests one word stands for, and the word itself when it is a plain
/// word the index can search on its own. `None` for a word that adds
/// nothing.
#[allow(clippy::type_complexity)]
fn word(
    raw: &str,
    quoted: bool,
    // `Some(not)` for a word that starts with a quote (after a `!` when
    // `not`): plain text, never a filter.
    literal: Option<bool>,
    // No quote before the first colon: the part before it may be a
    // shortcut name.
    named: bool,
    s: &mut Shortcuts,
    clock: &Clock,
) -> Result<Option<(Vec<Alt>, Option<String>)>, ParseError> {
    let err = |message: &str| ParseError {
        word: raw.to_owned(),
        message: message.to_owned(),
    };
    let (negate, rest) = match (literal, raw.strip_prefix('!')) {
        (Some(not), _) => (not, raw),
        (None, Some(r)) => (true, r),
        (None, None) => (false, raw),
    };
    let alt = |test: Test| Alt { test, negate };

    // A filter; any other `word:` is searched as plain text, so names
    // holding a colon still work. `!` before a filter with text
    // (`!folder:tax`) applies to the pair.
    if literal.is_none()
        && let Some((name, value)) = rest.split_once(':')
        && let Some(filter) = crate::filters::find(name)
    {
        let test = crate::filters::build(filter, value, quoted, clock).map_err(|m| err(&m))?;
        return Ok(Some((vec![alt(test)], None)));
    }

    // A saved search's shortcut, as one unit. Its value, if any, was split
    // off as a word of its own.
    if literal.is_none()
        && named
        && let Some(name) = rest.strip_suffix(':')
        && let Some((name, text)) = s.find(name)
    {
        let outermost = s.stack.is_empty();
        if outermost {
            s.top = rest.to_owned();
        }
        let test = saved(name, text, s, clock)?;
        return Ok(Some((vec![alt(test)], None)));
    }

    // Empty text, quoted or not, adds nothing.
    if rest.is_empty() {
        return Ok(None);
    }
    let test = plain(rest, quoted, false, false);
    // A positive word, case ignored, in the name: the index's fast search
    // handles it. Quoted text with spaces is also fine there.
    let fast = (!negate
        && !rest.is_empty()
        && matches!(
            &test,
            Test::Text {
                case: false,
                path: false,
                ..
            }
        ))
    .then(|| rest.to_owned());
    Ok(Some((vec![alt(test)], fast)))
}

/// The path separator of this system.
pub(crate) const SEP: char = std::path::MAIN_SEPARATOR;

/// A path typed with either slash, in this system's form.
pub(crate) fn path_text(s: &str) -> String {
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s.to_owned()
    }
}

/// A plain word: text, a wildcard pattern, or a path. Matched against the
/// full path when it holds `\` or `/`, or when `full_path`.
pub(crate) fn plain(s: &str, quoted: bool, case: bool, full_path: bool) -> Test {
    let path = full_path || s.contains('\\') || s.contains('/');
    let s = composed(s);
    let s = if path { path_text(&s) } else { s.into_owned() };
    let wild = !quoted && (s.contains('*') || s.contains('?'));
    let raw = s.clone();
    let s = if case {
        s
    } else {
        String::from_utf8(fold(&s)).expect("folding keeps UTF-8")
    };
    if wild {
        Test::Wild {
            pattern: s.chars().collect(),
            case,
            path,
        }
    } else {
        Test::Text {
            finder: Box::new(Finder::new(s.as_bytes()).into_owned()),
            case,
            path,
            raw,
            quoted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one_hour_ahead(_: i64) -> i64 {
        3_600
    }

    const CLOCK: Clock = Clock {
        now: 1_796_223_600,
        offset_at: &one_hour_ahead,
    };

    /// What starts a full path here: a drive letter on Windows, nothing
    /// before the `/` elsewhere.
    const TOP: &str = if cfg!(windows) { "C:" } else { "" };

    fn p(s: &str) -> Query {
        parse(s, &CLOCK).unwrap()
    }

    fn kinds(q: &Query) -> Vec<Vec<String>> {
        q.groups
            .iter()
            .map(|g| {
                g.0.iter()
                    .map(|a| {
                        let name = match &a.test {
                            Test::Text { case, path, .. } => format!("text{case}{path}"),
                            Test::Wild { .. } => "wild".into(),
                            Test::Regex(_) => "regex".into(),
                            Test::Ext(l) => format!("ext{}", l.join(";")),
                            Test::Size(..) => "size".into(),
                            Test::Modified(..) => "dm".into(),
                            Test::Created(..) => "dc".into(),
                            Test::Below(_) => "in".into(),
                            Test::Parent(_) => "parent".into(),
                            Test::Attributes { .. } => "attrib".into(),
                            Test::Files => "files".into(),
                            Test::Folders => "folders".into(),
                            Test::Both(..) => "both".into(),
                            Test::Visible => "visible".into(),
                            Test::Inside(_) => "inside".into(),
                            Test::InText(n) => format!("text {n}"),
                            Test::Saved(..) => "saved".into(),
                        };
                        if a.negate { format!("!{name}") } else { name }
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn plain_words_go_to_the_fast_search() {
        let q = p("  invoice   2026 ");
        assert_eq!(q.words, ["invoice", "2026"]);
        assert!(q.groups.is_empty());
        let q = p("\"annual report\"");
        assert_eq!(q.words, ["annual report"]);
        assert!(p("").is_everything());
    }

    fn term(text: &str, quoted: bool, case: bool, negate: bool) -> TextTerm {
        TextTerm {
            text: text.into(),
            quoted,
            case,
            negate,
            ocr: false,
            document: false,
        }
    }

    fn of_ocr(text: &str, quoted: bool) -> TextTerm {
        TextTerm {
            ocr: true,
            ..term(text, quoted, false, false)
        }
    }

    #[test]
    fn what_is_asked_of_a_name_is_asked_of_the_text_of_a_file() {
        let q = p("invoice \"annual report\" case:README !draft a|\"b c\"");
        assert_eq!(
            q.text_terms().unwrap(),
            [
                vec![term("invoice", false, false, false)],
                vec![term("annual report", true, false, false)],
                vec![term("README", false, true, false)],
                vec![term("draft", false, false, true)],
                vec![
                    term("a", false, false, false),
                    term("b c", true, false, false)
                ],
            ]
        );
        // Filters, wildcards, paths and regular expressions ask nothing of
        // the text: they stay tests of the file itself.
        let q = p("invoice ext:pdf *.pdf tax\\2026 regex:^a size:>1kb");
        assert_eq!(
            q.text_terms().unwrap(),
            [vec![term("invoice", false, false, false)]]
        );
        // Nothing that must be in the text: the text is not searched.
        assert!(p("ext:pdf").text_terms().is_none());
        assert!(p("!draft").text_terms().is_none());
        assert!(p("").text_terms().is_none());
        assert!(p("*.pdf").text_terms().is_none());
    }

    #[test]
    fn with_ocr_everything_plain_is_asked_of_the_text_in_one_go() {
        let q = p("ocrtext:invoice \"annual report\" case:README !draft a|ocrtext:\"b c\" ext:pdf");
        assert!(q.is_text_only() && q.words.is_empty());
        assert_eq!(
            q.in_text(),
            [vec![
                vec![term("annual report", true, false, false)],
                vec![term("README", false, true, false)],
                vec![term("draft", false, false, true)],
                vec![of_ocr("invoice", false)],
                vec![term("a", false, false, false), of_ocr("b c", true)],
            ]]
        );
        assert_eq!(kinds(&q), [vec!["text 0"], vec!["extpdf"]]);
        let pieces = q.text_terms().unwrap().concat();
        assert!(pieces.iter().all(|t| !t.negate) && pieces.len() == 5);

        // Alone each asks for any text, `ocrtext:` for any read by OCR.
        let q = p("content:");
        assert_eq!(q.in_text(), [InText::new()]);
        assert!(q.is_text_only() && q.text_terms().is_none());
        let q = p("ocrtext:");
        assert_eq!(q.in_text(), [vec![vec![of_ocr("", false)]]]);
        assert!(q.text_terms().is_none());
        assert_eq!(
            p("ocrtext: invoice").in_text(),
            [vec![
                vec![term("invoice", false, false, false)],
                vec![of_ocr("", false)]
            ]]
        );
    }

    #[test]
    fn content_asks_the_text_of_every_kind_of_file() {
        let q = p("content:invoice draft|content:\"b c\"");
        assert!(q.is_text_only());
        assert_eq!(
            q.in_text(),
            [vec![
                vec![term("invoice", false, false, false)],
                vec![
                    term("draft", false, false, false),
                    term("b c", true, false, false)
                ],
            ]]
        );
        assert_eq!(p("content:").in_text(), p("content: ").in_text());
        assert!(parse("content:inv*", &CLOCK).is_err());
        let q = p("invoice !content:draft");
        assert_eq!(kinds(&q), [vec!["!text 0"]]);
        // What OCR read and what is in any text are asked at once.
        assert_eq!(
            p("ocrtext:invoice content:").in_text(),
            [vec![vec![of_ocr("invoice", false)]]]
        );
    }

    #[test]
    fn doctext_asks_the_text_of_documents_only() {
        let of_document = |text: &str| TextTerm {
            document: true,
            ..term(text, false, false, false)
        };
        let q = p("doctext:invoice draft");
        assert!(q.is_text_only());
        assert_eq!(
            q.in_text(),
            [vec![
                vec![term("draft", false, false, false)],
                vec![of_document("invoice")]
            ]]
        );
        // Alone it asks for the text of any document.
        assert_eq!(p("doctext:").in_text(), [vec![vec![of_document("")]]]);
        assert!(p("doc:").in_text().is_empty());
    }

    #[test]
    fn a_negated_ocr_leaves_names_as_they_are() {
        let q = p("invoice !ocrtext:draft");
        assert!(!q.is_text_only());
        assert_eq!(q.words, ["invoice"]);
        assert_eq!(q.in_text(), [vec![vec![of_ocr("draft", false)]]]);
        assert_eq!(kinds(&q), [vec!["!text 0"]]);
        assert_eq!(
            q.text_terms().unwrap(),
            [vec![term("invoice", false, false, false)]]
        );
    }

    #[test]
    fn only_what_was_found_is_marked() {
        let saved = [("old", "ocrtext:draft 2023")];
        for text in ["ocrtext:invoice ext:pdf|!draft", "ocrtext:invoice !old:"] {
            let q = parse_with_shortcuts(text, &saved, &CLOCK).unwrap();
            assert_eq!(
                q.text_terms().unwrap(),
                [vec![of_ocr("invoice", false)]],
                "{text}"
            );
        }
    }

    #[test]
    fn ocr_takes_no_wildcards_outside_quotes() {
        assert!(parse("ocrtext:inv*", &CLOCK).is_err());
        assert!(parse("ocrtext:\"what?\"", &CLOCK).is_ok());
        assert!(p("invoice").in_text().is_empty());
        assert!(p("\"ocrtext:invoice\"").in_text().is_empty());
    }

    #[test]
    fn a_saved_search_with_ocr_keeps_its_words_as_typed() {
        let saved = [("bills", "ocrtext:invoice recu"), ("old", "ocrtext:draft")];
        let q = parse_with_shortcuts("bills: 2048", &saved, &CLOCK).unwrap();
        assert!(q.is_text_only());
        assert_eq!(q.in_text().len(), 1);
        assert!(q.in_text()[0].concat().iter().all(|t| !t.quoted));
        assert_eq!(q.in_text()[0].len(), 3);
        let q = parse_with_shortcuts("bills:|ext:pdf", &saved, &CLOCK).unwrap();
        let bills = &q.in_text()[0];
        assert!(bills.len() == 2 && bills.concat().iter().all(|t| !t.quoted));
        let q = parse_with_shortcuts("tax !old:", &saved, &CLOCK).unwrap();
        assert!(!q.is_text_only() && q.words == ["tax"]);
        assert_eq!(q.in_text().len(), 1);
        let q = parse_with_shortcuts("tax !bills:", &saved, &CLOCK).unwrap();
        assert!(!q.is_text_only() && q.words == ["tax"]);
        assert_eq!(q.in_text()[0].len(), 2);
    }

    #[test]
    fn or_not_and_wildcards() {
        let q = p("a | b c");
        assert_eq!(q.words, ["c"]);
        assert_eq!(kinds(&q), [["textfalsefalse", "textfalsefalse"]]);
        let q = p("a|b|c");
        assert_eq!(kinds(&q), [["textfalsefalse"; 3]]);
        let q = p("!tmp *.jpg \"a*b\"");
        assert_eq!(q.words, ["a*b"]);
        assert_eq!(kinds(&q), [["!textfalsefalse"], ["wild"]]);
        let q = p("| a |");
        assert_eq!(q.words, ["a"]);
    }

    #[test]
    fn paths_and_filters() {
        let folder = if cfg!(windows) {
            "C:/Users/My Files"
        } else {
            "/home/My Files"
        };
        let q = p(&format!(
            "docs/2026 ext:PDF;.Doc size:>1mb dm:today dc:2025 in:\"{folder}\""
        ));
        let want: Vec<Vec<String>> = ["textfalsetrue", "extpdf;doc", "size", "dm", "dc", "in"]
            .iter()
            .map(|k| vec![(*k).to_owned()])
            .collect();
        assert_eq!(kinds(&q), want);
        let q = p("file: folder:src !file:tmp case:README regex:^a.+z$");
        assert_eq!(
            kinds(&q),
            [["files"], ["both"], ["!both"], ["texttruefalse"], ["regex"]]
        );
        let q = p(&format!(
            "AUDIO: photo:beach path:tax parent:{TOP}/x attrib:hs !attrib:h"
        ));
        let audio = format!(
            "ext{}",
            crate::filters::find("audio")
                .unwrap()
                .extensions()
                .unwrap()
                .join(";")
        );
        assert_eq!(
            kinds(&q),
            [
                [audio.as_str()],
                ["both"],
                ["textfalsetrue"],
                ["parent"],
                ["attrib"],
                ["!attrib"]
            ]
        );
    }

    #[test]
    fn unknown_prefixes_are_plain_text() {
        let q = p("http:x Text:hello cat:photos");
        assert_eq!(q.words, ["http:x", "Text:hello", "cat:photos"]);
        let q = p("12:30");
        assert_eq!(q.words, ["12:30"]);
    }

    #[test]
    fn a_word_starting_with_a_quote_is_plain_text() {
        let q = p("\"!important\" \"in:box\" \"size:1\"x");
        assert_eq!(q.words, ["!important", "in:box", "size:1x"]);
        // Quotes later in the word: filters still apply.
        let q = p(&format!("in:\"{TOP}/My Files\" !\"old draft\""));
        assert_eq!(kinds(&q), [["in"], ["!textfalsefalse"]]);
        // `!` before the quote: names without that text.
        let q = p("!\"in:box\"");
        assert_eq!(kinds(&q), [["!textfalsefalse"]]);
        // Empty quotes add nothing.
        assert!(p("\"\" !\"\" \"\"\"\"").is_everything());
        assert_eq!(p("\"\" tax").words, ["tax"]);
        // A quoted part leaves no wildcards in the word.
        let q = p("path:\"C:/My Files/\"*.pdf");
        assert_eq!(kinds(&q), [["textfalsetrue"]]);
    }

    #[test]
    fn bad_values_name_the_word() {
        for bad in [
            "size:lots",
            "dm:soon",
            "ext:",
            "in:",
            "case:",
            "regex:(",
            "regex:",
            "dc:2026-13",
            "path:",
            "parent:",
            "attrib:",
            "attrib:r",
            "dm:smarch",
        ] {
            let e = parse(&format!("ok {bad} more"), &CLOCK).unwrap_err();
            assert_eq!(e.word, bad);
        }
        let huge = format!("regex:{}", "a{1000}{1000}");
        assert!(parse(&huge, &CLOCK).is_err());
    }
}
