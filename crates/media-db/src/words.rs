//! The words of the stored texts and the files that hold each. A search
//! looks for what is typed inside these words, not inside every text.
//!
//! The words are taken from the folded copies ([`crate::fold_text`]) without
//! any accents and kept in parts, each sealed in blocks of its own. A text stored since
//! waits: it is searched itself until [`MediaDb::index_words`] has made a
//! part of the waiting ones. Small parts are merged into larger ones. Where
//! a text was replaced or removed, its file is taken out of the part's
//! list of files; its words go with the next merge.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use redb::{ReadTransaction, ReadableTable, WriteTransaction};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::blocks::{self, At, Block, Blocks, MEMBERS, Opened};
use crate::crypt::Keys;
use crate::ids::{Ids, MAX_GROUP, bit};
use crate::search::{Hit, TextOf, bare};
use crate::store::{
    Def, Got, MediaDb, Reads, SEARCH, Tab, del, id_key, id_of, other, put, read, tab, write,
};
use crate::{Error, Result};

/// Blocks: the words of a part in their order, one to a line.
pub(crate) const WORDS: Tab = tab("words", 12);
/// Blocks: for each block of words the files that hold them.
pub(crate) const FOUND: Tab = tab("word files", 13);
/// The number of a part -> [`About`].
pub(crate) const PARTS: Tab = tab("word parts", 14);
/// The number of a part and a page -> which files the part answers for.
pub(crate) const LIVE: Tab = tab("word lists", 15);
/// Group of files -> those whose text is in no part yet.
pub(crate) const WAITS: Def = redb::TableDefinition::new("word waits");

/// Characters of a word that are kept together. A longer one is kept in
/// pieces that overlap by half.
const LONGEST: usize = 64;
/// So this much of what is looked for is inside one of them.
const SURE: usize = LONGEST / 2;
/// Bytes of words in one block, about.
const BLOCK: usize = 64 * 1024;
/// Bytes of the files that go with them, at most, before a block ends.
const BLOCK_FOUND: usize = 256 * 1024;
/// Bytes of text made into one part.
const BATCH: usize = 16 * 1024 * 1024;
/// So many parts of about one size are merged.
const MERGED: usize = 4;
/// Groups on one page of a part's list.
const PAGE: u64 = 224;
/// Rows removed in one change.
const SWEPT: usize = 4096;
/// With so many parts merging goes before texts that wait: a search looks
/// at every part.
const MANY: usize = 16;
const THREADS: usize = 8;

#[derive(Serialize, Deserialize, Debug, Clone, Copy)]
struct About {
    blocks: u32,
    /// Bytes before they are compressed.
    bytes: u64,
    /// The files it was made of.
    files: u64,
}

#[derive(Clone)]
struct Part {
    n: u32,
    about: About,
    /// The files it answers for.
    live: Arc<Ids>,
}

/// What is known of the index while the store is unlocked.
#[derive(Default)]
pub(crate) struct Index {
    parts: Vec<Part>,
    waits: BTreeMap<u64, u64>,
    /// Files whose text changed since a part was begun.
    changed: Option<HashMap<u64, u64>>,
    /// What unfinished parts left was looked for.
    swept: bool,
}

/// A change of which texts there are: for each group the files whose text
/// is another now, and those of them that have one.
pub(crate) type Changes = HashMap<u64, (u64, u64)>;

fn part_key(n: u32) -> [u8; 4] {
    n.to_be_bytes()
}

fn page_key(n: u32, page: u64) -> [u8; 12] {
    let mut key = [0; 12];
    key[..4].copy_from_slice(&part_key(n));
    key[4..].copy_from_slice(&page.to_be_bytes());
    key
}

fn block_at(part: u32, block: u32) -> At {
    At::alone(blocks::id(u64::from(part) << 24 | u64::from(block), 0))
}

/// The letters of these are written without spaces between words.
fn unspaced(c: char) -> bool {
    matches!(c,
        '\u{E00}'..='\u{EFF}' // Thai, Lao
        | '\u{1000}'..='\u{109F}' // Myanmar
        | '\u{1780}'..='\u{17FF}' // Khmer
        | '\u{3005}'..='\u{3007}'
        | '\u{3040}'..='\u{30FF}' // Hiragana, Katakana
        | '\u{31F0}'..='\u{31FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF66}'..='\u{FF9F}'
        | '\u{20000}'..='\u{3FFFF}')
}

/// Which run a character belongs to; none for what stands between words.
fn kind(c: char) -> Option<bool> {
    if unspaced(c) {
        Some(true)
    } else if c.is_alphanumeric() {
        Some(false)
    } else {
        None
    }
}

/// The runs of a folded text: words, and stretches of letters written
/// without spaces.
fn runs(text: &str) -> impl Iterator<Item = (bool, &str)> {
    let mut rest = text;
    std::iter::from_fn(move || {
        let start = rest.find(|c| kind(c).is_some())?;
        rest = &rest[start..];
        let of = rest.chars().next().and_then(kind)?;
        let end = rest.find(|c| kind(c) != Some(of)).unwrap_or(rest.len());
        let (run, after) = rest.split_at(end);
        rest = after;
        Some((of, run))
    })
}

/// Every stretch of `len` characters that begins at a multiple of `step`,
/// up to the one that holds the end.
fn stretches(run: &str, len: usize, step: usize, each: &mut dyn FnMut(&str)) {
    if run.len() <= len {
        return each(run);
    }
    let mut starts = run.char_indices().map(|(at, _)| at).step_by(step);
    let mut from = starts.next();
    while let Some(at) = from {
        match run[at..].char_indices().nth(len) {
            Some((end, _)) => each(&run[at..at + end]),
            None => return each(&run[at..]),
        }
        from = starts.next();
    }
}

/// The words of a folded text as they are kept.
fn words_of(text: &str, each: &mut dyn FnMut(&str)) {
    for (unspaced, run) in runs(text) {
        if unspaced {
            stretches(run, 2, 1, each);
        } else {
            stretches(run, LONGEST, SURE, each);
        }
    }
}

/// What is looked for, as pieces that must each be inside a word, and
/// whether files that hold them all are sure to hold it.
fn pieces_of(folded: &str) -> (Vec<String>, bool) {
    let mut pieces = Vec::new();
    let mut whole = 0;
    for (unspaced, run) in runs(folded) {
        whole = whole.max(run.len());
        if unspaced {
            stretches(run, 2, 1, &mut |piece| pieces.push(piece.to_owned()));
        } else {
            pieces.push(run.chars().take(SURE).collect());
        }
    }
    let sure = pieces.len() == 1 && pieces[0].len() == folded.len();
    pieces.sort_unstable();
    pieces.dedup();
    (pieces, sure)
}

fn put_number(out: &mut Vec<u8>, mut n: u64) {
    while n > 0x7F {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take_number(from: &mut &[u8]) -> Option<u64> {
    let mut n = 0;
    for shift in (0..63).step_by(7) {
        let (&byte, rest) = from.split_first()?;
        *from = rest;
        n |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

/// File numbers in their order, each as how far on it is.
fn put_files(out: &mut Vec<u8>, files: &[u32]) {
    let mut last = 0;
    for &id in files {
        put_number(out, u64::from(id - last));
        last = id;
    }
}

fn each_file(mut from: &[u8], each: &mut dyn FnMut(u32)) -> Option<()> {
    let mut last = 0u64;
    while !from.is_empty() {
        last = last.checked_add(take_number(&mut from)?)?;
        each(u32::try_from(last).ok()?);
    }
    Some(())
}

/// A block of words and their files, being filled or read.
#[derive(Default)]
struct Filled {
    words: Zeroizing<Vec<u8>>,
    lengths: Vec<u8>,
    files: Vec<u8>,
}

impl Filled {
    fn push(&mut self, word: &str, files: &[u32]) {
        self.words.extend_from_slice(word.as_bytes());
        self.words.push(b'\n');
        let before = self.files.len();
        put_files(&mut self.files, files);
        let length = (self.files.len() - before) as u32;
        self.lengths.extend_from_slice(&length.to_be_bytes());
    }

    fn is_full(&self) -> bool {
        self.words.len() >= BLOCK || self.files.len() >= BLOCK_FOUND
    }
}

/// The files of the words of a block: their lengths, then themselves.
struct Files {
    entry: Zeroizing<Vec<u8>>,
    /// Where those of each word begin, and where the last end.
    starts: Vec<usize>,
}

impl Files {
    fn of(entry: Zeroizing<Vec<u8>>, words: usize) -> Option<Self> {
        let mut at = words.checked_mul(4)?;
        let mut starts = Vec::with_capacity(words + 1);
        starts.push(at);
        for length in entry.get(..at)?.as_chunks().0 {
            at = at.checked_add(u32::from_be_bytes(*length) as usize)?;
            starts.push(at);
        }
        (at == entry.len()).then_some(Self { entry, starts })
    }

    fn word(&self, n: usize) -> Option<&[u8]> {
        self.entry
            .get(*self.starts.get(n)?..*self.starts.get(n + 1)?)
    }
}

/// The one entry of a sealed block of the index.
fn entry(
    from: &impl Reads,
    keys: &Keys,
    tab: &Tab,
    at: At,
) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    Ok(match blocks::load(from, keys, tab, at)? {
        Got::Some(mut block) => block.remove(&0),
        Got::None | Got::Bad => None,
    })
}

fn single(entry: Zeroizing<Vec<u8>>) -> Block {
    Block::from([(0, entry)])
}

impl Index {
    /// What the store says of its index; nothing when some of it is
    /// refused.
    pub(crate) fn load(rx: &ReadTransaction, keys: &Keys) -> io::Result<Option<Self>> {
        let mut index = Self::default();
        for key in rx.keys(PARTS.def)? {
            let Got::Some(about) = read::<About>(rx, keys, &PARTS, &key)? else {
                return Ok(None);
            };
            let Ok(n) = key.as_slice().try_into().map(u32::from_be_bytes) else {
                return Ok(None);
            };
            let mut live = Ids::default();
            for (key, sealed) in rx.range(LIVE.def, &page_key(n, 0), &page_key(n, u64::MAX))? {
                let masks = keys
                    .open(LIVE.n, &key, &sealed)
                    .and_then(|plain| postcard::from_bytes::<Vec<u64>>(&plain).ok());
                let (Some(page), Some(masks)) = (key.get(4..).and_then(id_of), masks) else {
                    return Ok(None);
                };
                for (at, mask) in (page.saturating_mul(PAGE)..).zip(masks) {
                    live.set(at, mask);
                }
            }
            let live = Arc::new(live);
            index.parts.push(Part { n, about, live });
        }
        for (key, mask) in rx.range(WAITS, &[], &[u8::MAX; 9])? {
            if let (Some(group), Some(mask)) = (id_of(&key), id_of(&mask)) {
                index.waits.insert(group, mask);
            }
        }
        Ok(Some(index))
    }

    /// Writes what a change of texts means for the index.
    pub(crate) fn write(
        &self,
        tx: &WriteTransaction,
        keys: &Keys,
        changes: &Changes,
    ) -> io::Result<()> {
        for part in &self.parts {
            let mut pages: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
            for (group, (changed, _)) in changes {
                if part.live.mask(*group) & changed != 0 {
                    let page = pages
                        .entry(group / PAGE)
                        .or_insert_with_key(|page| page_of(&part.live, *page));
                    page[(group % PAGE) as usize] &= !changed;
                }
            }
            for (page, masks) in pages {
                write(tx, keys, &LIVE, &page_key(part.n, page), &masks)?;
            }
        }
        for (group, change) in changes {
            set_waits(tx, *group, self.waiting(*group, *change))?;
        }
        Ok(())
    }

    fn waiting(&self, group: u64, (changed, there): (u64, u64)) -> u64 {
        self.waits.get(&group).copied().unwrap_or(0) & !changed | there
    }

    /// Takes a change over once it is written.
    pub(crate) fn take(&mut self, changes: &Changes) {
        for (group, change) in changes {
            for part in &mut self.parts {
                let live = part.live.mask(*group);
                if live & change.0 != 0 {
                    Arc::make_mut(&mut part.live).set(*group, live & !change.0);
                }
            }
            match self.waiting(*group, *change) {
                0 => self.waits.remove(group),
                mask => self.waits.insert(*group, mask),
            };
            if let Some(changed) = &mut self.changed {
                *changed.entry(*group).or_default() |= change.0;
            }
        }
    }

    /// The parts to merge next: several of one size, or one that has lost
    /// half of its files.
    fn to_merge(&self) -> Vec<u32> {
        let mut sizes: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for part in &self.parts {
            if part.live.count() * 2 < part.about.files {
                return vec![part.n];
            }
            let size = (part.about.bytes >> 20).max(1).ilog2() / 2;
            sizes.entry(size).or_default().push(part.n);
        }
        let several = sizes.into_values().find(|parts| parts.len() >= MERGED);
        several.unwrap_or_default()
    }
}

fn page_of(live: &Ids, page: u64) -> Vec<u64> {
    let first = page * PAGE;
    (first..first + PAGE)
        .map(|group| live.mask(group))
        .collect()
}

fn set_waits(tx: &WriteTransaction, group: u64, mask: u64) -> io::Result<()> {
    match mask {
        0 => del(tx, WAITS, &id_key(group)),
        mask => put(tx, WAITS, &id_key(group), &id_key(mask)),
    }
}

/// Every text waits: for a store without an index.
pub(crate) fn all_wait(tx: &WriteTransaction) -> io::Result<()> {
    let copies = tx.open_table(SEARCH.def).map_err(other)?;
    let mut waits = tx.open_table(WAITS).map_err(other)?;
    let mut from = Vec::new();
    // From group to group: their pieces are not looked at.
    loop {
        let mut rows = copies.range::<&[u8]>(from.as_slice()..).map_err(other)?;
        let Some((key, _)) = rows.next().transpose().map_err(other)? else {
            return Ok(());
        };
        let Some(group) = id_of(key.value()) else {
            return Ok(());
        };
        let mask = id_key(u64::MAX);
        waits
            .insert(id_key(group).as_slice(), mask.as_slice())
            .map_err(other)?;
        let Some(next) = group.checked_add(1) else {
            return Ok(());
        };
        from = id_key(next).to_vec();
    }
}

/// The index as it was at one moment, for a search.
struct View {
    rx: ReadTransaction,
    keys: Arc<Keys>,
    parts: Vec<Part>,
    waits: Vec<(u64, u64)>,
}

/// Runs `work` on every number below `count` on several threads, and gives
/// what each thread made.
fn shared_out<T: Send>(
    count: usize,
    each_takes: usize,
    work: impl Fn(&mut dyn Iterator<Item = usize>) -> io::Result<T> + Sync,
) -> io::Result<Vec<T>> {
    let cores = thread::available_parallelism().map_or(1, |n| n.get());
    let threads = cores.min(THREADS).min(count.div_ceil(each_takes)).max(1);
    let next = AtomicUsize::new(0);
    let numbers = || {
        std::iter::from_fn(|| {
            let n = next.fetch_add(1, Ordering::Relaxed);
            (n < count).then_some(n)
        })
    };
    if threads == 1 {
        return Ok(vec![work(&mut numbers())?]);
    }
    thread::scope(|scope| {
        let running: Vec<_> = (0..threads)
            .map(|_| scope.spawn(|| work(&mut numbers())))
            .collect();
        let ended = running.into_iter().map(|one| {
            one.join()
                .unwrap_or_else(|_| Err(io::Error::other("a search thread stopped")))
        });
        ended.collect()
    })
}

impl View {
    /// For each piece the files with a word that holds it; the number of a
    /// part when some of it is refused.
    fn look_up(
        &self,
        pieces: &[String],
        cancel: &AtomicBool,
    ) -> io::Result<std::result::Result<Vec<Ids>, u32>> {
        let blocks: Vec<(usize, u32)> = (self.parts.iter().enumerate())
            .flat_map(|(at, part)| (0..part.about.blocks).map(move |block| (at, block)))
            .collect();
        if pieces.is_empty() {
            return Ok(Ok(Vec::new()));
        }
        let bad = Mutex::new(None);
        let found = shared_out(blocks.len(), 4, |numbers| {
            let mut found = vec![Ids::default(); pieces.len()];
            for n in numbers {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let part = &self.parts[blocks[n].0];
                if self
                    .in_block(part, blocks[n].1, pieces, &mut found)?
                    .is_none()
                {
                    *bad.lock().unwrap_or_else(PoisonError::into_inner) = Some(part.n);
                }
            }
            Ok(found)
        })?;
        if let Some(part) = bad.into_inner().unwrap_or_else(PoisonError::into_inner) {
            return Ok(Err(part));
        }
        let mut found = found.into_iter();
        let mut all = found.next().unwrap_or_default();
        for more in found {
            for (a, b) in all.iter_mut().zip(&more) {
                a.add(b);
            }
        }
        Ok(Ok(all))
    }

    fn in_block(
        &self,
        part: &Part,
        block: u32,
        pieces: &[String],
        found: &mut [Ids],
    ) -> io::Result<Option<()>> {
        let at = block_at(part.n, block);
        let Some(words) = entry(&self.rx, &self.keys, &WORDS, at)? else {
            return Ok(None);
        };
        let Ok(words) = std::str::from_utf8(&words) else {
            return Ok(None);
        };
        let lines = |text: &str| text.bytes().filter(|b| *b == b'\n').count();
        let mut files: Option<Files> = None;
        for (piece, found) in pieces.iter().zip(found) {
            let (mut from, mut line) = (0, 0);
            while let Some(at) = words[from..].find(piece.as_str()) {
                line += lines(&words[from..from + at]);
                if files.is_none() {
                    let Some(entry) = entry(&self.rx, &self.keys, &FOUND, block_at(part.n, block))?
                    else {
                        return Ok(None);
                    };
                    files = Files::of(entry, lines(words));
                }
                let of_word = files.as_ref().and_then(|files| files.word(line));
                let mut take = |id: u32| {
                    if part.live.holds(u64::from(id)) {
                        found.insert(u64::from(id));
                    }
                };
                if of_word.and_then(|w| each_file(w, &mut take)).is_none() {
                    return Ok(None);
                }
                // On with the next word.
                let Some(end) = words[from + at..].find('\n') else {
                    break;
                };
                from += at + end + 1;
                line += 1;
            }
        }
        Ok(Some(()))
    }

    /// Calls `each` with every folded copy of a group's wanted files. Gives
    /// the blocks that are refused.
    fn copies(
        &self,
        group: u64,
        mask: u64,
        each: &mut dyn FnMut(u64, &str),
    ) -> io::Result<Vec<At>> {
        copies(&self.rx, &self.keys, group, mask, each)
    }

    /// The files of `groups` whose folded copy passes `test`, where one is
    /// asked for, in the order of their numbers.
    fn hits(
        &self,
        groups: &[(u64, u64)],
        test: Option<Test>,
        cancel: &AtomicBool,
        refused: &Mutex<Vec<At>>,
    ) -> io::Result<Vec<Hit>> {
        const TAKEN: usize = 32;
        let shares = groups.len().div_ceil(TAKEN);
        let hits = shared_out(shares, 1, |numbers| {
            let mut hits = Vec::new();
            let mut files = Blocks::new(&self.rx, self.keys.clone());
            for n in numbers {
                let share = &groups[n * TAKEN..groups.len().min((n + 1) * TAKEN)];
                for &(group, mask) in share {
                    if cancel.load(Ordering::Relaxed) {
                        return Ok(hits);
                    }
                    let mut passed = mask;
                    if let Some(test) = test {
                        passed = 0;
                        // What a file was read by is asked once its text is
                        // there to be looked at.
                        let mut problem = None;
                        let bad = self.copies(group, mask, &mut |id, text| {
                            let of = match files.file(id) {
                                Ok(Got::Some(file)) => file.text_of(),
                                Ok(_) => return,
                                Err(e) => return problem = Some(e),
                            };
                            if test(text, of) {
                                passed |= bit(id);
                            }
                        })?;
                        if let Some(e) = problem {
                            return Err(e);
                        }
                        if !bad.is_empty() {
                            let mut refused =
                                refused.lock().unwrap_or_else(PoisonError::into_inner);
                            refused.extend(bad);
                        }
                    }
                    for member in (0..MEMBERS as u8).filter(|m| passed & (1 << m) != 0) {
                        let id = blocks::id(group, member);
                        if let Got::Some(file) = files.file(id)? {
                            hits.push(Hit::new(id, file));
                        }
                    }
                }
            }
            Ok(hits)
        })?;
        let mut hits = hits.concat();
        hits.sort_unstable_by_key(|hit| hit.id);
        Ok(hits)
    }
}

/// See [`View::copies`].
fn copies(
    rx: &ReadTransaction,
    keys: &Keys,
    group: u64,
    mask: u64,
    each: &mut dyn FnMut(u64, &str),
) -> io::Result<Vec<At>> {
    let (from, to) = blocks::group_range(group);
    let table = rx.open_table(SEARCH.def).map_err(other)?;
    let mut rows = table
        .range::<&[u8]>(from.as_slice()..=to.as_slice())
        .map_err(other)?;
    let wanted = |at: &At| at.file().is_none_or(|id| mask & bit(id) != 0);
    let mut bad = Vec::new();
    let mut sealed = Vec::new();
    let mut now: Option<At> = None;
    loop {
        let row = rows.next().transpose().map_err(other)?;
        let next = row.as_ref().and_then(|(key, _)| At::of_key(key.value()));
        if let Some(at) = now.filter(|at| next != now && wanted(at)) {
            match Opened::of(keys, &SEARCH, at, &sealed) {
                Some(block) => {
                    for (member, text) in block.entries() {
                        if mask & (1 << member) != 0 {
                            let text = std::str::from_utf8(text).unwrap_or_default();
                            each(blocks::id(group, member), &bare(text));
                        }
                    }
                }
                None => bad.push(at),
            }
        }
        if next != now {
            sealed.clear();
        }
        now = next;
        match row {
            Some((_, piece)) if next.as_ref().is_some_and(&wanted) => {
                sealed.extend_from_slice(piece.value());
            }
            Some(_) => {}
            None => return Ok(bad),
        }
    }
}

/// Asks a folded copy, and what it is the text of.
type Test<'a> = &'a (dyn Fn(&str, TextOf) -> bool + Sync);

/// One piece of text a search looks for.
#[derive(Debug, Clone, Default)]
pub struct Wanted {
    /// As [`crate::normalize`] writes it, without accents.
    pub folded: String,
    /// The text must not hold it.
    pub negate: bool,
    /// The folded copy says all there is to say. If not, a negated piece
    /// asks nothing here.
    pub plain: bool,
    /// Only in texts read by OCR.
    pub ocr: bool,
    /// Only in the text of documents.
    pub document: bool,
    /// Any text will do; `folded` is not looked at.
    pub any: bool,
}

impl Wanted {
    /// Whether a folded copy may hold what is wanted; final when `plain`.
    pub fn may_be_in(&self, folded: &str, of: TextOf) -> bool {
        if self.negate && !self.plain {
            return true;
        }
        let holds = self.any || !self.folded.is_empty() && folded.contains(&self.folded);
        (holds && of.is(self.ocr, self.document)) != self.negate
    }
}

impl MediaDb {
    fn view(&self) -> Result<View> {
        // Changes are made with this held: what is in memory and in the
        // file belongs together.
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        Ok(View {
            rx: self.reader()?,
            keys: un.keys.clone(),
            parts: un.words.parts.clone(),
            waits: un.words.waits.iter().map(|(g, m)| (*g, *m)).collect(),
        })
    }

    /// The files whose text the plugin for documents read, and those that
    /// are documents.
    fn documents(&self) -> Result<(Ids, Ids)> {
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        Ok((un.read_as_documents.clone(), un.documents.clone()))
    }

    /// The files whose folded copy passes what is wanted: every group, by
    /// one of its pieces. None when it was cancelled.
    pub fn find_texts(
        &self,
        wanted: &[Vec<Wanted>],
        cancel: &AtomicBool,
    ) -> Result<Option<Vec<Hit>>> {
        let pieces: Vec<(Vec<String>, bool)> = wanted
            .iter()
            .flatten()
            .map(|w| {
                if w.any || w.negate && !w.plain {
                    (Vec::new(), true)
                } else {
                    pieces_of(&w.folded)
                }
            })
            .collect();
        let mut all: Vec<String> = pieces.iter().flat_map(|p| p.0.clone()).collect();
        all.sort_unstable();
        all.dedup();
        let by_reader = wanted.iter().flatten().any(|w| w.ocr || w.document);
        let (read_as_documents, documents) = match by_reader {
            true => self.documents()?,
            false => Default::default(),
        };
        let (view, found) = loop {
            let view = self.view()?;
            match view.look_up(&all, cancel)? {
                Ok(found) => break (view, found),
                // Its texts are looked at themselves.
                Err(part) => self.drop_part(part)?,
            }
        };
        let mut live = Ids::default();
        for part in &view.parts {
            live.add(&part.live);
        }
        let mut passed = live.clone();
        let mut sure = true;
        let mut of_piece = pieces.iter();
        for group in wanted {
            let mut any_of = Ids::default();
            for (w, (pieces, whole)) in group.iter().zip(of_piece.by_ref()) {
                if w.negate && !w.plain {
                    any_of.add(&live);
                    continue;
                }
                let mut holds = if !w.any && w.folded.is_empty() {
                    Ids::default()
                } else {
                    live.clone()
                };
                for piece in pieces {
                    if let Ok(at) = all.binary_search(piece) {
                        holds.keep(&found[at]);
                    }
                }
                sure &= *whole || w.folded.is_empty();
                if w.ocr {
                    holds.remove(&read_as_documents);
                }
                if w.document {
                    holds.keep(&documents);
                }
                if w.negate && *whole {
                    let mut without = live.clone();
                    without.remove(&holds);
                    any_of.add(&without);
                } else if w.negate {
                    any_of.add(&live);
                } else {
                    any_of.add(&holds);
                }
            }
            passed.keep(&any_of);
        }
        let test = |text: &str, of: TextOf| {
            !text.trim().is_empty()
                && wanted
                    .iter()
                    .all(|group| group.iter().any(|w| w.may_be_in(text, of)))
        };
        let refused = Mutex::new(Vec::new());
        let groups: Vec<(u64, u64)> = passed.groups().collect();
        let mut hits = view.hits(&groups, (!sure).then_some(&test), cancel, &refused)?;
        hits.extend(view.hits(&view.waits, Some(&test), cancel, &refused)?);
        hits.sort_unstable_by_key(|hit| hit.id);
        drop(view);
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        if self.locked() {
            return Err(Error::Locked);
        }
        for at in refused.into_inner().unwrap_or_else(PoisonError::into_inner) {
            self.refuse_block(at)?;
        }
        Ok(Some(hits))
    }
}

/// Writes a part block by block, in changes of their own: searches go on
/// meanwhile.
struct Making<'a> {
    db: &'a MediaDb,
    keys: Arc<Keys>,
    n: u32,
    about: About,
    now: Filled,
    ready: Vec<Filled>,
}

impl<'a> Making<'a> {
    /// Blocks written in one change.
    const TOGETHER: usize = 8;

    fn new(db: &'a MediaDb, keys: Arc<Keys>, n: u32) -> Self {
        let about = About {
            blocks: 0,
            bytes: 0,
            files: 0,
        };
        Self {
            db,
            keys,
            n,
            about,
            now: Filled::default(),
            ready: Vec::new(),
        }
    }

    fn push(&mut self, word: &str, files: &[u32]) -> Result<()> {
        if files.is_empty() {
            return Ok(());
        }
        self.now.push(word, files);
        if self.now.is_full() {
            self.ready.push(std::mem::take(&mut self.now));
            if self.ready.len() >= Self::TOGETHER {
                self.write()?;
            }
        }
        Ok(())
    }

    fn write(&mut self) -> Result<()> {
        let ready = std::mem::take(&mut self.ready);
        self.db.change_index(true, |tx| {
            for filled in ready {
                let at = block_at(self.n, self.about.blocks);
                let mut files = Zeroizing::new(filled.lengths);
                files.extend_from_slice(&filled.files);
                self.about.bytes += (filled.words.len() + files.len()) as u64;
                blocks::save(tx, &self.keys, &WORDS, at, &single(filled.words))?;
                blocks::save(tx, &self.keys, &FOUND, at, &single(files))?;
                self.about.blocks += 1;
            }
            Ok(())
        })?;
        Ok(())
    }

    fn end(mut self) -> Result<(u32, About)> {
        if !self.now.words.is_empty() {
            self.ready.push(std::mem::take(&mut self.now));
        }
        self.write()?;
        Ok((self.n, self.about))
    }
}

/// The words of a part in their order, with their files.
struct Reading<'a> {
    view: &'a View,
    part: &'a Part,
    blocks: Range<u32>,
    words: std::vec::IntoIter<Zeroizing<String>>,
    files: Option<Files>,
    line: usize,
    word: Option<Zeroizing<String>>,
}

impl<'a> Reading<'a> {
    fn new(view: &'a View, part: &'a Part) -> Result<Self> {
        let mut reading = Self {
            view,
            part,
            blocks: 0..part.about.blocks,
            words: Vec::new().into_iter(),
            files: None,
            line: 0,
            word: None,
        };
        reading.on()?;
        Ok(reading)
    }

    fn on(&mut self) -> Result<()> {
        self.line += 1;
        self.word = self.words.next();
        while self.word.is_none() {
            let Some(block) = self.blocks.next() else {
                return Ok(());
            };
            let at = block_at(self.part.n, block);
            let load = |tab| entry(&self.view.rx, &self.view.keys, tab, at);
            let (Some(words), Some(files)) = (load(&WORDS)?, load(&FOUND)?) else {
                return Err(Error::Unreadable);
            };
            let words = std::str::from_utf8(&words).map_err(|_| Error::Unreadable)?;
            let words: Vec<_> = words
                .lines()
                .map(|w| Zeroizing::new(w.to_owned()))
                .collect();
            self.files = Some(Files::of(files, words.len()).ok_or(Error::Unreadable)?);
            self.words = words.into_iter();
            self.line = 0;
            self.word = self.words.next();
        }
        Ok(())
    }

    /// Adds the files of the present word this part still answers for.
    fn files(&self, out: &mut Vec<u32>) -> Result<()> {
        let files = self.files.as_ref().and_then(|f| f.word(self.line));
        let mut take = |id: u32| {
            if self.part.live.holds(u64::from(id)) {
                out.push(id);
            }
        };
        files
            .and_then(|files| each_file(files, &mut take))
            .ok_or(Error::Unreadable)
    }
}

impl MediaDb {
    /// A change of the index alone. Nobody waits for it but who changes
    /// something too. `of_part`: a part that is being made, which ends when
    /// the store was emptied or locked since it was begun.
    fn change_index(
        &self,
        of_part: bool,
        change: impl FnOnce(&WriteTransaction) -> io::Result<()>,
    ) -> Result<()> {
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        if of_part {
            let guard = self.guard();
            let un = guard.as_ref().ok_or(Error::Locked)?;
            if un.words.changed.is_none() {
                return Err(Error::Stopped);
            }
        }
        self.force_if_due(&mut writing)?;
        let tx = self.unforced_tx()?;
        change(&tx)?;
        tx.commit().map_err(other)?;
        Ok(())
    }

    /// Removes the blocks of parts that are not there: merged ones, and
    /// what an unfinished one left.
    fn sweep(&self) -> Result<()> {
        let parts: Vec<u32> = {
            let guard = self.guard();
            let un = guard.as_ref().ok_or(Error::Locked)?;
            un.words.parts.iter().map(|p| p.n).collect()
        };
        for tab in [&WORDS, &FOUND] {
            let mut from = vec![0];
            loop {
                let mut gone = Vec::new();
                {
                    let rx = self.reader()?;
                    let table = rx.open_table(tab.def).map_err(other)?;
                    while gone.len() < SWEPT {
                        let mut rows = table.range::<&[u8]>(from.as_slice()..).map_err(other)?;
                        let Some(key) = rows.next().transpose().map_err(other)?.map(|r| r.0) else {
                            break;
                        };
                        let part = At::of_key(key.value()).map_or(0, |at| (at.group >> 24) as u32);
                        let next = block_at(part.saturating_add(1), 0).key().to_vec();
                        if !parts.contains(&part) {
                            let rows = table
                                .range::<&[u8]>(from.as_slice()..next.as_slice())
                                .map_err(other)?;
                            for row in rows.take(SWEPT - gone.len()) {
                                gone.push(row.map_err(other)?.0.value().to_vec());
                            }
                            if gone.len() == SWEPT {
                                break;
                            }
                        }
                        from = next;
                    }
                }
                if gone.is_empty() {
                    break;
                }
                self.change_index(false, |tx| {
                    gone.iter().try_for_each(|key| del(tx, tab.def, key))
                })?;
            }
        }
        if let Some(un) = self.guard().as_mut() {
            un.words.swept = true;
        }
        Ok(())
    }

    /// Texts wait to be indexed, or parts to be merged.
    pub fn index_due(&self) -> bool {
        let guard = self.guard();
        guard.as_ref().is_some_and(|un| {
            let low = |group: &u64| *group < MAX_GROUP;
            un.words.waits.keys().any(low) || !un.words.to_merge().is_empty()
        })
    }

    /// How many texts wait to be indexed. After an update from a store
    /// without an index it is higher than there are.
    pub fn texts_waiting(&self) -> u64 {
        let guard = self.guard();
        guard.as_ref().map_or(0, |un| {
            let masks = un.words.waits.values();
            masks.map(|mask| u64::from(mask.count_ones())).sum()
        })
    }

    /// Files whose text is in the index, and those whose text waits.
    #[doc(hidden)]
    pub fn indexed(&self) -> Result<(u64, u64, usize)> {
        let view = self.view()?;
        let live = view.parts.iter().map(|p| p.live.count()).sum();
        let waits = view.waits.iter().map(|w| u64::from(w.1.count_ones()));
        Ok((live, waits.sum(), view.parts.len()))
    }

    /// Makes a part of texts that wait, or merges some. `go_on` is asked
    /// now and then; when it says no, nothing is changed. Gives whether
    /// there was something to do.
    pub fn index_words(&self, go_on: &dyn Fn() -> bool) -> Result<bool> {
        if !self.index_due() {
            return Ok(false);
        }
        let swept = self.guard().as_ref().is_some_and(|un| un.words.swept);
        if !swept {
            self.sweep()?;
        }
        let parts = self.guard().as_ref().map_or(0, |un| un.words.parts.len());
        let merged = if parts >= MANY {
            self.merge(go_on)
        } else {
            Ok(false)
        };
        let done =
            merged.and_then(|merged| Ok(merged || self.make_part(go_on)? || self.merge(go_on)?));
        if let Some(un) = self.guard().as_mut() {
            un.words.changed = None;
            un.words.swept &= done.is_ok();
        }
        done
    }

    /// The number of the next part. From here on it is kept which texts
    /// change.
    fn begin_part(&self) -> Result<(View, u32)> {
        {
            let mut guard = self.guard();
            let un = guard.as_mut().ok_or(Error::Locked)?;
            un.words.changed = Some(HashMap::new());
        }
        let view = self.view()?;
        let n = view.parts.iter().map(|p| p.n).max().unwrap_or(0) + 1;
        if n >> 30 != 0 {
            return Err(Error::Unreadable);
        }
        Ok((view, n))
    }

    fn make_part(&self, go_on: &dyn Fn() -> bool) -> Result<bool> {
        let (view, n) = self.begin_part()?;
        let mut words: HashMap<Box<str>, Vec<u32>> = HashMap::new();
        let (mut bytes, mut refused) = (0, Vec::new());
        let mut taken = Vec::new();
        let mut live = Ids::default();
        for &(group, mask) in view.waits.iter().take_while(|w| w.0 < MAX_GROUP) {
            if bytes >= BATCH || taken.len() >= 4096 {
                break;
            }
            if !go_on() || self.locked() {
                return Err(Error::Stopped);
            }
            let mut left = 0;
            let bad = view.copies(group, mask, &mut |id, text| {
                if bytes >= BATCH || !go_on() {
                    left |= bit(id);
                    return;
                }
                if text.trim().is_empty() {
                    return;
                }
                bytes += text.len();
                live.insert(id);
                let id = id as u32;
                words_of(text, &mut |word| match words.get_mut(word) {
                    Some(files) => {
                        // A group's own blocks come before the one they
                        // share: the numbers are put in order at the end.
                        if files.last() != Some(&id) {
                            files.push(id);
                        }
                    }
                    None => {
                        words.insert(word.into(), vec![id]);
                    }
                });
            })?;
            refused.extend(bad);
            taken.push((group, mask & !left));
        }
        if !go_on() {
            return Err(Error::Stopped);
        }
        if taken.is_empty() {
            return Ok(false);
        }
        let keys = view.keys.clone();
        drop(view);
        for at in refused {
            self.refuse_block(at)?;
        }
        let mut words: Vec<(Box<str>, Vec<u32>)> = words.into_iter().collect();
        words.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut making = Making::new(self, keys, n);
        for (word, files) in &mut words {
            files.sort_unstable();
            files.dedup();
            making.push(word, files)?;
        }
        let (n, about) = making.end()?;
        self.end_part(n, about, &[], |changed| {
            for (group, mask) in changed {
                live.set(*group, live.mask(*group) & !mask);
            }
            (live, taken)
        })?;
        Ok(true)
    }

    fn merge(&self, go_on: &dyn Fn() -> bool) -> Result<bool> {
        let (view, n) = self.begin_part()?;
        let merged = match self.guard().as_ref() {
            Some(un) => un.words.to_merge(),
            None => return Err(Error::Locked),
        };
        if merged.is_empty() {
            return Ok(false);
        }
        let parts: Vec<&Part> = view
            .parts
            .iter()
            .filter(|p| merged.contains(&p.n))
            .collect();
        let made = self.merged(&view, &parts, n, go_on);
        let (n, about) = match made {
            // Its texts wait again; what was made is swept.
            Err(Error::Unreadable) => {
                drop(view);
                for part in merged {
                    self.drop_part(part)?;
                }
                return Ok(true);
            }
            made => made?,
        };
        drop(view);
        self.end_part(n, about, &merged, |_| (Ids::default(), Vec::new()))?;
        self.sweep()?;
        Ok(true)
    }

    fn merged(
        &self,
        view: &View,
        parts: &[&Part],
        n: u32,
        go_on: &dyn Fn() -> bool,
    ) -> Result<(u32, About)> {
        let mut from = Vec::with_capacity(parts.len());
        for part in parts {
            from.push(Reading::new(view, part)?);
        }
        let mut making = Making::new(self, view.keys.clone(), n);
        let mut files = Vec::new();
        for count in 0u64.. {
            if count % 65_536 == 0 && !go_on() {
                return Err(Error::Stopped);
            }
            let least = from.iter().filter_map(|r| r.word.as_deref()).min();
            let Some(word) = least.cloned().map(Zeroizing::new) else {
                break;
            };
            files.clear();
            for reading in &mut from {
                if reading.word.as_deref() == Some(&*word) {
                    reading.files(&mut files)?;
                    reading.on()?;
                }
            }
            files.sort_unstable();
            making.push(&word, &files)?;
        }
        making.end()
    }

    /// The new part takes the place of the merged ones and of waiting
    /// texts. `what` is told which texts changed meanwhile and gives the
    /// files of the part and those that wait no more.
    fn end_part(
        &self,
        n: u32,
        mut about: About,
        merged: &[u32],
        what: impl FnOnce(&HashMap<u64, u64>) -> (Ids, Vec<(u64, u64)>),
    ) -> Result<()> {
        let mut writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        // Everything of the part is on the disk before the old ones go.
        self.force(&mut writing)?;
        let mut guard = self.guard();
        let un = guard.as_mut().ok_or(Error::Locked)?;
        // Emptied, or locked and unlocked, meanwhile.
        let changed = un.words.changed.take().ok_or(Error::Stopped)?;
        let (mut live, taken) = what(&changed);
        for part in un.words.parts.iter().filter(|p| merged.contains(&p.n)) {
            live.add(&part.live);
        }
        about.files = live.count();
        let waits: Vec<(u64, u64)> = taken
            .into_iter()
            .map(|(group, mask)| {
                let changed = changed.get(&group).copied().unwrap_or(0);
                let now = un.words.waits.get(&group).copied().unwrap_or(0);
                (group, now & !(mask & !changed))
            })
            .collect();
        let tx = self.unforced_tx()?;
        for part in merged {
            remove_part(&tx, *part)?;
        }
        let made = about.files > 0;
        if made {
            write(&tx, &un.keys, &PARTS, &part_key(n), &about)?;
            let pages: std::collections::BTreeSet<u64> =
                live.groups().map(|(group, _)| group / PAGE).collect();
            for page in pages {
                let masks = page_of(&live, page);
                write(&tx, &un.keys, &LIVE, &page_key(n, page), &masks)?;
            }
        }
        for (group, mask) in &waits {
            set_waits(&tx, *group, *mask)?;
        }
        tx.commit().map_err(other)?;
        un.words.parts.retain(|p| !merged.contains(&p.n));
        if made {
            let live = Arc::new(live);
            un.words.parts.push(Part { n, about, live });
        } else {
            un.words.swept = false;
        }
        for (group, mask) in waits {
            match mask {
                0 => un.words.waits.remove(&group),
                mask => un.words.waits.insert(group, mask),
            };
        }
        Ok(())
    }

    /// The texts of a part that is refused wait again.
    fn drop_part(&self, n: u32) -> Result<()> {
        let (_writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let Some(at) = un.words.parts.iter().position(|p| p.n == n) else {
            return Ok(());
        };
        let live = un.words.parts[at].live.clone();
        let tx = self.unforced_tx()?;
        remove_part(&tx, n)?;
        let mut waits = Vec::new();
        for (group, mask) in live.groups() {
            let mask = mask | un.words.waits.get(&group).copied().unwrap_or(0);
            set_waits(&tx, group, mask)?;
            waits.push((group, mask));
        }
        tx.commit().map_err(other)?;
        un.words.parts.remove(at);
        un.words.waits.extend(waits);
        un.words.swept = false;
        Ok(())
    }
}

fn remove_part(tx: &WriteTransaction, n: u32) -> io::Result<()> {
    del(tx, PARTS.def, &part_key(n))?;
    for (key, _) in tx.range(LIVE.def, &page_key(n, 0), &page_key(n, u64::MAX))? {
        del(tx, LIVE.def, &key)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "words_tests.rs"]
mod tests;
