//! How the text of a file is kept: once, as the simplified copy that is
//! searched ([`crate::fold_text`]) and what that copy lacks of the text as
//! it was read. The place of a line in its picture takes eight bytes.

use serde::{Deserialize, Serialize};

use crate::records::{Line, TextRecord};
use crate::search::fold_stored;

/// What is kept of a text beside its simplified copy.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct Kept {
    model: String,
    /// The bytes of the whole text.
    len: u32,
    /// How many characters are as in the copy before each of `odd`.
    runs: Vec<u8>,
    /// The characters that are not as in the copy.
    odd: String,
    /// The text itself, where copy and characters do not make it.
    whole: Option<String>,
    /// The places of the lines: the first byte of every x, then the second,
    /// then those of y, width and height.
    places: Vec<u8>,
    /// For each line how far on in the text it starts, and its length.
    spans: Vec<u8>,
    /// The lines themselves, where one is no part of the text.
    lines: Option<Vec<String>>,
}

fn put_number(out: &mut Vec<u8>, mut n: usize) {
    while n > 0x7F {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn take_number(from: &mut &[u8]) -> Option<usize> {
    let mut n = 0usize;
    for shift in (0..35).step_by(7) {
        let (&byte, rest) = from.split_first()?;
        *from = rest;
        n |= usize::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(n);
        }
    }
    None
}

/// What a character of the text is in the copy, at most.
fn in_copy(c: char, out: &mut String) {
    out.clear();
    if c.is_whitespace() {
        out.push(' ');
    } else {
        fold_stored(c, out);
    }
}

fn differences(text: &str, copy: &str) -> (Vec<u8>, String) {
    let (mut runs, mut odd) = (Vec::new(), String::new());
    let (mut rest, mut run) = (copy, 0);
    let mut folded = String::new();
    for c in text.chars() {
        if let Some(after) = rest.strip_prefix(c) {
            rest = after;
            run += 1;
            continue;
        }
        put_number(&mut runs, run);
        run = 0;
        odd.push(c);
        in_copy(c, &mut folded);
        rest = rest.strip_prefix(folded.as_str()).unwrap_or(rest);
    }
    (runs, odd)
}

fn rebuilt(copy: &str, mut runs: &[u8], odd: &str, len: usize) -> Option<String> {
    let mut out = String::with_capacity(len);
    let mut rest = copy;
    let mut folded = String::new();
    for c in odd.chars() {
        let run = take_number(&mut runs)?;
        let end = match rest.char_indices().nth(run) {
            Some((end, _)) => end,
            None if rest.chars().count() == run => rest.len(),
            None => return None,
        };
        out.push_str(&rest[..end]);
        rest = &rest[end..];
        out.push(c);
        in_copy(c, &mut folded);
        rest = rest.strip_prefix(folded.as_str()).unwrap_or(rest);
    }
    out.push_str(rest);
    (out.len() == len).then_some(out)
}

/// Where the text goes on after white space.
fn next_word(text: &str, from: usize) -> usize {
    text.len() - text[from..].trim_start().len()
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |n| from + n)
}

/// Where each line is in the text; nothing when one is not in it.
fn spans(text: &str, lines: &[Line]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(lines.len() * 2);
    let mut at = 0;
    for line in lines {
        let from = next_word(text, at);
        let start = from + text[from..].find(line.text.as_str())?;
        put_number(&mut out, start - from);
        at = start + line.text.len();
        let to_the_end = line_end(text, start) == at;
        put_number(&mut out, if to_the_end { 0 } else { line.text.len() + 1 });
    }
    Some(out)
}

fn of_spans(text: &str, mut spans: &[u8], count: usize) -> Option<Vec<String>> {
    let mut out = Vec::with_capacity(count);
    let mut at = 0;
    for _ in 0..count {
        let from = next_word(text, at);
        let start = from.checked_add(take_number(&mut spans)?)?;
        text.get(start..)?;
        at = match take_number(&mut spans)? {
            0 => line_end(text, start),
            n => start.checked_add(n - 1)?,
        };
        out.push(text.get(start..at)?.to_owned());
    }
    Some(out)
}

fn places(lines: &[Line]) -> Vec<u8> {
    let numbers: Vec<[u8; 8]> = lines
        .iter()
        .map(|l| {
            let mut out = [0; 8];
            for (at, share) in out.chunks_mut(2).zip([l.x, l.y, l.width, l.height]) {
                let n = (share.clamp(0.0, 1.0) * f32::from(u16::MAX)).round() as u16;
                at.copy_from_slice(&n.to_be_bytes());
            }
            out
        })
        .collect();
    (0..8)
        .flat_map(|column| numbers.iter().map(move |n| n[column]))
        .collect()
}

/// The simplified copy and what is kept beside it.
pub(crate) fn pack(record: &TextRecord) -> (String, Kept) {
    let text = &record.text;
    let copy = crate::search::fold_text(text);
    let (runs, odd) = differences(text, &copy);
    let same = rebuilt(&copy, &runs, &odd, text.len()).as_ref() == Some(text);
    let (runs, odd, whole) = if same {
        (runs, odd, None)
    } else {
        (Vec::new(), String::new(), Some(text.clone()))
    };
    let found = spans(text, &record.boxes).filter(|found| {
        let back = of_spans(text, found, record.boxes.len());
        back.is_some_and(|back| back.iter().eq(record.boxes.iter().map(|l| &l.text)))
    });
    let lines = match found {
        Some(_) => None,
        None => Some(record.boxes.iter().map(|l| l.text.clone()).collect()),
    };
    let kept = Kept {
        model: record.model.clone(),
        len: text.len() as u32,
        runs,
        odd,
        whole,
        places: places(&record.boxes),
        spans: found.unwrap_or_default(),
        lines,
    };
    (copy, kept)
}

/// The text as it was read; nothing when copy and rest do not belong
/// together.
pub(crate) fn unpack(copy: &str, kept: Kept) -> Option<TextRecord> {
    let text = match kept.whole {
        Some(text) => text,
        None => rebuilt(copy, &kept.runs, &kept.odd, kept.len as usize)?,
    };
    let count = kept.places.len() / 8;
    let lines = match kept.lines {
        Some(lines) => lines,
        None => of_spans(&text, &kept.spans, count)?,
    };
    if lines.len() != count {
        return None;
    }
    let share = |line: usize, n: usize| {
        let byte = |column: usize| kept.places[column * count + line];
        f32::from(u16::from_be_bytes([byte(2 * n), byte(2 * n + 1)])) / f32::from(u16::MAX)
    };
    let boxes = lines
        .into_iter()
        .enumerate()
        .map(|(n, text)| Line {
            x: share(n, 0),
            y: share(n, 1),
            width: share(n, 2),
            height: share(n, 3),
            text,
        })
        .collect();
    Some(TextRecord {
        model: kept.model,
        text,
        boxes,
    })
}

#[cfg(test)]
#[path = "packed_tests.rs"]
mod tests;
