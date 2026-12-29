//! Files found by the text read from them: which files of the store match
//! a search term, and the line of a file's text that shows the match.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use core_protocol::message::{MAX_MATCH_LINE, MAX_MATCH_PARTS, MarkTerm, MatchLine};
use media_db::{MediaDb, TextOf, Wanted, normalize};
use preview::text::{apart, found_in};
use query_engine::{InText, TextFound, TextTerm};

use crate::Shared;

/// One piece of text looked for, ready to compare.
struct Needle {
    /// Any text will do.
    blank: bool,
    /// Only in text read by OCR.
    ocr: bool,
    /// Only in the text of documents.
    document: bool,
    /// Small letters, no accents: what the stored search copy is asked.
    folded: String,
    /// As the whole text is asked: with the case and the accents the term
    /// keeps.
    exact: String,
    keep_case: bool,
    keep_accents: bool,
    negate: bool,
}

impl Needle {
    fn of(term: &TextTerm) -> Self {
        Self {
            blank: term.is_blank(),
            ocr: term.ocr,
            document: term.document,
            folded: normalize(&term.text, false, false),
            exact: normalize(&term.text, term.case, term.quoted),
            keep_case: term.case,
            keep_accents: term.quoted,
            negate: term.negate,
        }
    }

    /// The folded copy says all there is to say.
    fn plain(&self) -> bool {
        !self.keep_case && !self.keep_accents
    }
}

/// Whether the text holds what is looked for. Nothing but spaces is
/// looked for in no text.
fn holds(text: &str, looked_for: &str) -> bool {
    !looked_for.is_empty() && text.contains(looked_for)
}

/// What a search term asks of a file's text.
pub(crate) struct Terms(Vec<Vec<Needle>>);

impl Terms {
    pub fn of(groups: &[Vec<TextTerm>]) -> Self {
        Self(
            groups
                .iter()
                .map(|g| g.iter().map(Needle::of).collect())
                .collect(),
        )
    }

    /// The pieces looked for, for marking them in a file.
    pub fn pieces(&self) -> Vec<MarkTerm> {
        self.0
            .iter()
            .flatten()
            .filter(|n| !n.negate && !n.exact.is_empty())
            .map(|n| MarkTerm {
                text: n.exact.clone(),
                case: n.keep_case,
                accents: n.keep_accents,
            })
            .collect()
    }

    /// The same, as the store is asked. What it gives is final when
    /// [`Self::folded_is_enough`].
    fn wanted(&self) -> Vec<Vec<Wanted>> {
        let one = |n: &Needle| Wanted {
            folded: n.folded.clone(),
            negate: n.negate,
            plain: n.plain(),
            ocr: n.ocr,
            document: n.document,
            any: n.blank,
        };
        let groups = self.0.iter();
        groups.map(|g| g.iter().map(one).collect()).collect()
    }

    fn folded_is_enough(&self) -> bool {
        self.0.iter().flatten().all(Needle::plain)
    }

    /// Whether the text matches, case and accents counted where the term
    /// says so; `of`: what it is the text of.
    pub fn matches(&self, text: &str, of: TextOf) -> bool {
        // The text in each of the four ways it is compared, made when
        // first asked for.
        let mut forms: [Option<String>; 4] = [None, None, None, None];
        self.0.iter().all(|group| {
            group.iter().any(|n| {
                let form = forms[usize::from(n.keep_case) * 2 + usize::from(n.keep_accents)]
                    .get_or_insert_with(|| normalize(text, n.keep_case, n.keep_accents));
                let holds = n.blank || holds(form, &n.exact);
                (holds && of.is(n.ocr, n.document)) != n.negate
            })
        })
    }

    /// The first line of the text that holds what was looked for, with
    /// those parts marked. Text looked for across a line break is shown
    /// by its words.
    pub fn line(&self, text: &str) -> Option<MatchLine> {
        let wanted: Vec<&Needle> = self.0.iter().flatten().filter(|n| !n.negate).collect();
        let whole: Vec<(&str, &Needle)> = wanted.iter().map(|n| (n.exact.as_str(), *n)).collect();
        let words: Vec<(&str, &Needle)> = wanted
            .iter()
            .flat_map(|n| n.exact.split(' ').map(move |w| (w, *n)))
            .collect();
        [whole, words].iter().find_map(|pieces| {
            text.lines().find_map(|line| {
                let line = line.trim();
                let mut bold: Vec<(usize, usize)> = pieces
                    .iter()
                    .filter(|(piece, _)| !piece.is_empty())
                    .flat_map(|(piece, n)| found_in(line, piece, n.keep_case, n.keep_accents))
                    .collect();
                if bold.is_empty() {
                    return None;
                }
                bold.sort_unstable();
                Some(cut(line, &apart(bold)))
            })
        })
    }
}

/// Characters shown before the first match of a line too long to show
/// whole.
const LEAD: usize = 40;
/// Characters of a line shown.
const SHOWN: usize = 160;

/// The line, or the part of a long one around its first match.
fn cut(line: &str, bold: &[(usize, usize)]) -> MatchLine {
    let first = bold.first().map_or(0, |b| b.0);
    let chars = line.chars().count();
    let lead = line[..first].chars().count();
    let skip = if chars <= SHOWN {
        0
    } else {
        lead.saturating_sub(LEAD).min(chars - SHOWN)
    };
    let from = line.char_indices().nth(skip).map_or(line.len(), |c| c.0);
    // As many characters as are shown and fit a message, with the marks
    // of a cut line.
    let room = MAX_MATCH_LINE - 2 * '…'.len_utf8();
    let to = line[from..]
        .char_indices()
        .map(|(at, c)| from + at + c.len_utf8())
        .take(SHOWN)
        .take_while(|end| end - from <= room)
        .last()
        .unwrap_or(from);
    let mut text = String::with_capacity(to - from + 8);
    if from > 0 {
        text.push('…');
    }
    let moved = text.len();
    text.push_str(&line[from..to]);
    if to < line.len() {
        text.push('…');
    }
    let bold = bold
        .iter()
        .filter(|(start, _)| *start >= from && *start < to)
        .take(MAX_MATCH_PARTS)
        .map(|(start, end)| {
            let at = |n: usize| (n.min(to) - from + moved) as u32;
            (at(*start), at(*end))
        })
        .collect();
    MatchLine { text, bold }
}

/// What a search asks of the text of files.
pub(crate) struct Asked {
    /// Files whose text matches are found as those are whose name does.
    pub also: Option<Terms>,
    /// What `content:`, `ocrtext:` and `doctext:` look for ([`query_engine::Query::in_text`]).
    pub sets: Vec<InText>,
    /// The pieces to mark in the line shown.
    pub pieces: Terms,
}

/// The files of one search found by their text.
pub(crate) struct Found {
    pub files: TextFound,
    pieces: Terms,
    /// None while nothing is protected: there is no text.
    db: Option<Arc<MediaDb>>,
}

impl Found {
    /// The matching line of the file at that path, when it was found by
    /// its text.
    pub fn line(&self, path: &str) -> Option<MatchLine> {
        if !self.files.holds(path) {
            return None;
        }
        let db = self.db.as_ref()?;
        let text = db.text(db.id_of(path).ok()??).ok()??;
        self.pieces.line(&text.text)
    }
}

/// The files whose text matches; none when it was cancelled, while the
/// store is locked, and when no text matches a search
/// without `content:`, `ocrtext:` and `doctext:`.
fn find(shared: &Shared, asked: Asked, cancel: &AtomicBool) -> Option<Found> {
    if shared.settings().settings.images.protection.is_empty() {
        // Nothing was read from any file.
        let sets = asked.sets.iter().map(|_| Vec::new());
        return Some(Found {
            files: TextFound::default().with_sets(sets),
            pieces: asked.pieces,
            db: None,
        });
    }
    let db = {
        let mut st = shared.images.state();
        shared.images.db(&mut st, shared)
    }?;
    let also = match &asked.also {
        Some(terms) => matching(&db, terms, cancel)?,
        None => Vec::new(),
    };
    let sets = asked.sets.iter().map(|set| in_text(&db, set, cancel));
    let sets = sets.collect::<Option<Vec<_>>>()?;
    (!also.is_empty() || !sets.is_empty()).then(|| Found {
        files: TextFound::new(also).with_sets(sets),
        pieces: asked.pieces,
        db: Some(db),
    })
}

/// The files whose text holds what a set of `content:`, `ocrtext:` and
/// `doctext:` asks.
pub(crate) fn in_text(db: &MediaDb, set: &InText, cancel: &AtomicBool) -> Option<Vec<String>> {
    matching(db, &Terms::of(set), cancel)
}

/// The paths of the files of the store that have text and whose text
/// matches.
pub(crate) fn matching(db: &MediaDb, terms: &Terms, cancel: &AtomicBool) -> Option<Vec<String>> {
    // In the order of their numbers: texts next to each other are stored
    // together.
    let hits = db.find_texts(&terms.wanted(), cancel).ok()??;
    if terms.folded_is_enough() {
        return Some(hits.into_iter().map(|h| h.path).collect());
    }
    let mut texts = db.texts().ok()?;
    let mut files = Vec::new();
    for hit in hits {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match texts.text(hit.id) {
            Ok(Some(record)) if terms.matches(&record.text, hit.of) => files.push(hit.path),
            // Locked meanwhile: the files found so far are not all.
            Err(media_db::Error::Locked) => return None,
            _ => {}
        }
    }
    Some(files)
}

/// The files of one search being looked up by their text. Dropped, the
/// look-up ends.
pub(crate) struct Looking {
    cancel: Arc<AtomicBool>,
    found: mpsc::Receiver<Option<Found>>,
}

impl Drop for Looking {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Looking {
    /// Begins to look, on a thread of its own, which `threads` keeps.
    /// Nothing is looked up while no protection is set, except for `content:`,
    /// `ocrtext:` and `doctext:`, which then hear that there is no text.
    pub fn start(
        shared: &Arc<Shared>,
        asked: Asked,
        threads: &mut Vec<thread::JoinHandle<()>>,
    ) -> Option<Self> {
        if asked.sets.is_empty() && shared.settings().settings.images.protection.is_empty() {
            return None;
        }
        threads.retain(|t| !t.is_finished());
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, found) = mpsc::channel();
        let (shared, stop) = (Arc::clone(shared), Arc::clone(&cancel));
        let thread = thread::Builder::new()
            .name("text-search".into())
            .spawn(move || {
                let _ = send.send(find(&shared, asked, &stop));
            })
            .ok()?;
        threads.push(thread);
        Some(Self { cancel, found })
    }

    /// `None` while it is still looked up, then what was found.
    pub fn poll(&self) -> Option<Option<Found>> {
        match self.found.try_recv() {
            Ok(found) => Some(found),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(None),
        }
    }
}

/// How long the text of files is searched for a paired machine. It waits
/// three seconds for the whole answer.
const PEER_LIMIT: Duration = Duration::from_secs(2);

/// The files whose text matches, for a paired machine; none when that
/// takes longer than [`PEER_LIMIT`].
pub(crate) fn find_for_peer(shared: &Shared, asked: Asked) -> Option<Found> {
    within(PEER_LIMIT, |cancel| find(shared, asked, cancel))
}

/// What `work` gives within `limit`; after that it is cancelled and gives
/// nothing.
fn within<T: Send>(
    limit: Duration,
    work: impl FnOnce(&AtomicBool) -> Option<T> + Send,
) -> Option<T> {
    let cancel = AtomicBool::new(false);
    let (send, receive) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(|| {
            let _ = send.send(work(&cancel));
        });
        let done = receive.recv_timeout(limit).ok().flatten();
        cancel.store(true, Ordering::Relaxed);
        done
    })
}

#[cfg(test)]
#[path = "text_search_tests.rs"]
mod tests;
