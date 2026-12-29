//! Search in what is read from images.

use std::borrow::Cow;
use std::collections::HashSet;
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread;

use core_protocol::message::ImageId;

use crate::blocks::{self, At, Blocks, MEMBERS, Opened};
use crate::crypt::Keys;
use crate::images::category_range;
use crate::records::{FileRecord, Task};
use crate::store::{
    CATS, DESCRIBED, Got, META, MediaDb, NEXT_KEY, Reads, SEARCH, id_key, id_of, other,
};
use crate::{Error, Result};

/// The fewest characters a text search takes.
pub const MIN_NEEDLE: usize = 3;
/// From this many image numbers on, a text search is shared out among
/// the processor's cores.
const SHARED_FROM: u64 = 4096;

/// The text with every letter and its accent as one character, where there
/// is one: some files store them as two.
pub fn composed(text: &str) -> Cow<'_, str> {
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(text)
}

/// Text as a search compares it: small letters unless `keep_case`, no
/// accents unless `keep_accents`, and every run of spaces and line breaks
/// one space.
pub fn normalize(text: &str, keep_case: bool, keep_accents: bool) -> String {
    spaced(text, |c, out| fold_char(c, keep_case, keep_accents, out))
}

/// The text with `fold` for each character and single spaces.
fn spaced(text: &str, fold: impl Fn(char, &mut String)) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in composed(text).chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if std::mem::take(&mut space) {
            out.push(' ');
        }
        fold(c, &mut out);
    }
    out
}

/// One character as [`normalize`] writes it. An accent no single character
/// holds together with its letter is left out with the accents.
pub fn fold_char(c: char, keep_case: bool, keep_accents: bool, out: &mut String) {
    if !keep_accents && is_accent(c) {
        return;
    }
    let mut put = |c: char| out.push(if keep_accents { c } else { bare_letter(c) });
    if keep_case {
        put(c);
    } else {
        c.to_lowercase().for_each(put);
    }
}

fn is_accent(c: char) -> bool {
    ('\u{300}'..='\u{36F}').contains(&c)
}

/// The copy of a text that is stored for searching: small letters, single
/// spaces, and no accents but those of [`rarer`] letters, which [`bare`]
/// leaves out when the copy is searched. Stored texts are put together from
/// their copies by this rule, so another one needs another format.
pub fn fold_text(text: &str) -> String {
    spaced(text, fold_stored)
}

/// One character as [`fold_text`] writes it.
pub(crate) fn fold_stored(c: char, out: &mut String) {
    if !is_accent(c) {
        c.to_lowercase().for_each(|c| out.push(plain_letter(c)));
    }
}

/// A stored copy as it is compared with what is looked for.
pub(crate) fn bare(copy: &str) -> Cow<'_, str> {
    // The bytes that the rarer letters begin with.
    let begins = |b: u8| matches!(b, 0xC6..=0xC9 | 0xE1);
    if copy.bytes().any(begins) && copy.chars().any(rarer) {
        Cow::Owned(copy.chars().map(bare_letter).collect())
    } else {
        Cow::Borrowed(copy)
    }
}

/// Latin letters beyond those of most of Europe, such as the Vietnamese,
/// and the old Greek ones.
fn rarer(c: char) -> bool {
    matches!(c, '\u{180}'..='\u{24F}' | '\u{1E00}'..='\u{1FFF}')
}

/// A Latin, Greek or Cyrillic letter without its accents; any other
/// character as it is.
fn bare_letter(c: char) -> char {
    let plain = plain_letter(c);
    if plain != c || !rarer(c) {
        return plain;
    }
    let mut letter = [0; 4];
    icu_normalizer::DecomposingNormalizerBorrowed::new_nfd()
        .normalize(c.encode_utf8(&mut letter))
        .chars()
        .next()
        .filter(|base| base.is_alphabetic())
        .map_or(c, plain_letter)
}

/// [`bare_letter`] for the letters of most of Europe.
fn plain_letter(c: char) -> char {
    const LATIN: &[(&str, char)] = &[
        ("àáâãäåāăą", 'a'),
        ("çćĉċč", 'c'),
        ("ďđ", 'd'),
        ("èéêëēĕėęě", 'e'),
        ("ĝğġģ", 'g'),
        ("ĥħ", 'h'),
        ("ìíîïĩīĭįı", 'i'),
        ("ĵ", 'j'),
        ("ķ", 'k'),
        ("ĺļľŀł", 'l'),
        ("ñńņňŉ", 'n'),
        ("òóôõöøōŏő", 'o'),
        ("ŕŗř", 'r'),
        ("śŝşšș", 's'),
        ("ţťŧț", 't'),
        ("ùúûüũūŭůűų", 'u'),
        ("ŵ", 'w'),
        ("ýÿŷ", 'y'),
        ("źżž", 'z'),
        ("ÀÁÂÃÄÅĀĂĄ", 'A'),
        ("ÇĆĈĊČ", 'C'),
        ("ĎĐ", 'D'),
        ("ÈÉÊËĒĔĖĘĚ", 'E'),
        ("ĜĞĠĢ", 'G'),
        ("ĤĦ", 'H'),
        ("ÌÍÎÏĨĪĬĮİ", 'I'),
        ("Ĵ", 'J'),
        ("Ķ", 'K'),
        ("ĹĻĽĿŁ", 'L'),
        ("ÑŃŅŇ", 'N'),
        ("ÒÓÔÕÖØŌŎŐ", 'O'),
        ("ŔŖŘ", 'R'),
        ("ŚŜŞŠȘ", 'S'),
        ("ŢŤŦȚ", 'T'),
        ("ÙÚÛÜŨŪŬŮŰŲ", 'U'),
        ("Ŵ", 'W'),
        ("ÝŸŶ", 'Y'),
        ("ŹŻŽ", 'Z'),
        ("άἀἁὰᾶ", 'α'),
        ("έὲ", 'ε'),
        ("ήὴῆ", 'η'),
        ("ίϊΐὶῖ", 'ι'),
        ("όὸ", 'ο'),
        ("ύϋΰὺῦ", 'υ'),
        ("ώὼῶ", 'ω'),
        ("ѐё", 'е'),
        ("ѝ", 'и'),
        ("ЀЁ", 'Е'),
        ("Ѝ", 'И'),
    ];
    const GREEK_CAPITALS: [(char, char); 7] = [
        ('Ά', 'Α'),
        ('Έ', 'Ε'),
        ('Ή', 'Η'),
        ('Ί', 'Ι'),
        ('Ό', 'Ο'),
        ('Ύ', 'Υ'),
        ('Ώ', 'Ω'),
    ];
    if c.is_ascii() {
        return c;
    }
    if let Some((_, plain)) = GREEK_CAPITALS.iter().find(|(with, _)| *with == c) {
        return *plain;
    }
    LATIN
        .iter()
        .find(|(with, _)| with.contains(c))
        .map_or(c, |(_, plain)| *plain)
}

/// What a file's text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextOf {
    /// Read by OCR.
    pub ocr: bool,
    /// The text of a document. That of a PDF is, whatever read it.
    pub document: bool,
}

impl TextOf {
    /// Whether it is what is asked for: text read by OCR, the text of a
    /// document.
    pub fn is(self, ocr: bool, document: bool) -> bool {
        (self.ocr || !ocr) && (self.document || !document)
    }
}

/// An image a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub id: ImageId,
    pub path: String,
    pub of: TextOf,
    /// Only the first part of its text is stored.
    pub cut: bool,
}

impl Hit {
    pub(crate) fn new(id: ImageId, file: FileRecord) -> Self {
        Self {
            id,
            of: file.text_of(),
            path: file.image.path,
            cut: file.cut,
        }
    }
}

/// What a search met that is refused.
#[derive(Default)]
struct Refused {
    texts: Vec<At>,
    descriptions: Vec<u64>,
}

fn lock(bad: &Mutex<Refused>) -> MutexGuard<'_, Refused> {
    bad.lock().unwrap_or_else(PoisonError::into_inner)
}

impl MediaDb {
    /// Every image whose text or description holds the needle, in any
    /// letter case. The lower-case copies are decrypted one by one, from
    /// start to end. Rows are given in parts; false when it was
    /// cancelled.
    pub fn search_text(
        &self,
        needle: &str,
        cancel: &AtomicBool,
        part: usize,
        rows: &mut dyn FnMut(Vec<Hit>),
    ) -> Result<bool> {
        if needle.chars().count() < MIN_NEEDLE {
            return Ok(true);
        }
        let needle = fold_text(needle);
        self.scan_all(&|text| text.contains(&needle), cancel, part, rows)
    }

    fn scan_all(
        &self,
        test: &(dyn Fn(&str) -> bool + Sync),
        cancel: &AtomicBool,
        part: usize,
        rows: &mut dyn FnMut(Vec<Hit>),
    ) -> Result<bool> {
        let keys = self.keys()?;
        let part = part.max(1);
        // The image numbers are shared out among the processor's cores.
        let stored = self.reader()?.get(META, NEXT_KEY)?;
        let end = stored.as_deref().and_then(id_of).unwrap_or(1);
        let cores = thread::available_parallelism().map_or(1, |n| n.get() as u64);
        let shares = if end < SHARED_FROM { 1 } else { cores.min(8) };
        let step = (end / shares / MEMBERS).saturating_add(1);
        let mut locked = false;
        let bad = Mutex::new(Refused::default());
        let (send, receive) = mpsc::channel();
        let scanned = thread::scope(|scope| {
            let scans: Vec<_> = (0..shares)
                .map(|n| {
                    let (send, keys, bad) = (send.clone(), &keys, &bad);
                    let (from, to) = (n.saturating_mul(step), (n + 1).saturating_mul(step));
                    scope.spawn(move || self.scan(keys, test, cancel, from..to, &send, bad))
                })
                .collect();
            drop(send);
            let mut out = Vec::new();
            // No rows are given once the store is locked; the scans end
            // when nobody takes their rows.
            for hit in receive {
                out.push(hit);
                if out.len() == part && !cancel.load(Ordering::Relaxed) {
                    if self.locked() {
                        locked = true;
                        break;
                    }
                    rows(std::mem::take(&mut out));
                }
            }
            if !locked && !out.is_empty() && !cancel.load(Ordering::Relaxed) {
                if self.locked() {
                    locked = true;
                } else {
                    rows(out);
                }
            }
            let mut scanned = Ok(());
            for scan in scans {
                let one = scan
                    .join()
                    .unwrap_or_else(|_| Err(io::Error::other("a search thread stopped")));
                scanned = scanned.and(one);
            }
            scanned
        });
        scanned?;
        if locked {
            return Err(Error::Locked);
        }
        if cancel.load(Ordering::Relaxed) {
            return Ok(false);
        }
        let bad = bad.into_inner().unwrap_or_else(PoisonError::into_inner);
        for at in bad.texts {
            self.refuse_block(at)?;
        }
        for id in bad.descriptions {
            self.refuse(id, &[Task::Tag])?;
        }
        Ok(true)
    }

    /// The text of a block that is refused is read again.
    pub(crate) fn refuse_block(&self, at: At) -> Result<()> {
        let (_writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        w.refuse_text(at)?;
        w.commit()?;
        Ok(())
    }

    /// Searches the folded copies of a range of blocks.
    #[allow(clippy::too_many_arguments)]
    fn scan(
        &self,
        keys: &Arc<Keys>,
        test: &(dyn Fn(&str) -> bool + Sync),
        cancel: &AtomicBool,
        groups: Range<u64>,
        send: &mpsc::Sender<Hit>,
        bad: &Mutex<Refused>,
    ) -> io::Result<()> {
        let rx = self.reader()?;
        let mut files = Blocks::new(self.reader()?, keys.clone());
        let mut found = HashSet::new();
        // Gives false when nobody takes the rows.
        let mut hit = |id: u64| -> io::Result<bool> {
            if !found.insert(id) {
                return Ok(true);
            }
            Ok(match files.file(id)? {
                Got::Some(file) => send.send(Hit::new(id, file)).is_ok(),
                Got::None | Got::Bad => true,
            })
        };
        let holds = |text: &[u8]| std::str::from_utf8(text).is_ok_and(test);

        let table = rx.open_table(SEARCH.def).map_err(other)?;
        let (from, to) = (groups.start.to_be_bytes(), groups.end.to_be_bytes());
        let mut rows = table
            .range::<&[u8]>(from.as_slice()..to.as_slice())
            .map_err(other)?;
        let mut sealed = Vec::new();
        let mut now: Option<At> = None;
        loop {
            let row = rows.next().transpose().map_err(other)?;
            let next = row.as_ref().and_then(|(key, _)| At::of_key(key.value()));
            if let Some(at) = now.filter(|_| next != now) {
                if cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                match Opened::of(keys, &SEARCH, at, &sealed) {
                    Some(block) => {
                        for (member, text) in block.entries() {
                            if holds(text) && !hit(blocks::id(at.group, member))? {
                                return Ok(());
                            }
                        }
                    }
                    None => lock(bad).texts.push(at),
                }
                sealed.clear();
            }
            now = next;
            match row {
                Some((_, piece)) => sealed.extend_from_slice(piece.value()),
                None => break,
            }
        }
        let table = rx.open_table(DESCRIBED.def).map_err(other)?;
        let first = |group: u64| id_key(blocks::id(group, 0));
        let (from, to) = (first(groups.start), first(groups.end));
        for row in table
            .range::<&[u8]>(from.as_slice()..to.as_slice())
            .map_err(other)?
        {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let (key, sealed) = row.map_err(other)?;
            let Some(id) = id_of(key.value()) else {
                continue;
            };
            match keys.open(DESCRIBED.n, key.value(), sealed.value()) {
                Some(plain) => {
                    if holds(&plain) && !hit(id)? {
                        break;
                    }
                }
                None => lock(bad).descriptions.push(id),
            }
        }
        Ok(())
    }

    /// Every image with that category at that score or above, highest
    /// first.
    pub fn search_category(&self, name: &str, least: f32) -> Result<Vec<(Hit, f32)>> {
        let keys = self.keys()?;
        let rx = self.reader()?;
        let mut files = Blocks::new(self.reader()?, keys.clone());
        let (from, to) = category_range(&keys, name);
        let mut out = Vec::new();
        let mut bad = Vec::new();
        for (key, sealed) in rx.range(CATS.def, &from, &to)? {
            let Some(id) = key.get(32..).and_then(id_of) else {
                continue;
            };
            let score = keys
                .open(CATS.n, &key, &sealed)
                .and_then(|plain| Some(f32::from_be_bytes(plain.as_slice().try_into().ok()?)));
            let Some(score) = score else {
                bad.push(id);
                continue;
            };
            if score < least {
                continue;
            }
            if let Got::Some(file) = files.file(id)? {
                out.push((Hit::new(id, file), score));
            }
        }
        drop(rx);
        // A refused row: the image is tagged again.
        for id in bad {
            out.retain(|(hit, _)| hit.id != id);
            self.refuse(id, &[Task::Tag])?;
        }
        out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.id.cmp(&b.0.id)));
        Ok(out)
    }
}

#[cfg(test)]
#[path = "search_tests.rs"]
mod tests;
