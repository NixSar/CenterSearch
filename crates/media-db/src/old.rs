//! Reading a store of format 2, for its conversion: a record of its own
//! for every file, text, work and copy of a text.

use std::io;

use core_protocol::message::TextBox;
use redb::ReadTransaction;
use serde::Deserialize;

use crate::crypt::Keys;
use crate::records::{Image, Line, Task, TextRecord, Work};
use crate::store::{Def, Got, Tab, id_key, read, tab};

pub(crate) const FORMAT: u32 = 2;

pub(crate) const IMAGES: Tab = tab("images", 1);
pub(crate) const TEXT: Tab = tab("text", 2);
#[cfg(test)]
pub(crate) const SEARCH: Tab = tab("search", 3);
pub(crate) const WORK: Tab = tab("work", 7);
/// There when every text is stored composed (`search::composed`).
pub(crate) const TEXTS_KEY: &[u8] = b"texts";

/// What tells whether anything is stored.
pub(crate) const RECORDS: [Def; 1] = [IMAGES.def];

#[derive(Deserialize)]
struct Text {
    model: String,
    text: String,
    boxes: Vec<TextBox>,
}

/// All that is kept of a file in format 2, as this version keeps it.
#[derive(Debug, PartialEq)]
pub(crate) struct Stored {
    pub image: Image,
    pub work: [Work; 3],
    pub text: Option<TextRecord>,
}

fn text(rx: &ReadTransaction, keys: &Keys, id: u64) -> io::Result<Got<TextRecord>> {
    Ok(match read::<Text>(rx, keys, &TEXT, &id_key(id))? {
        Got::Some(old) => {
            let record = TextRecord {
                model: old.model,
                text: crate::search::composed(&old.text).into_owned(),
                boxes: old.boxes.into_iter().map(Line::from).collect(),
            };
            if record.check().is_ok() {
                Got::Some(record)
            } else {
                Got::Bad
            }
        }
        Got::None => Got::None,
        Got::Bad => Got::Bad,
    })
}

/// A file with its work and text. Work that is refused, or whose result
/// is, waits; nothing for a file whose own record is refused.
pub(crate) fn stored(
    rx: &ReadTransaction,
    keys: &Keys,
    id: u64,
    composed: bool,
) -> io::Result<Option<Stored>> {
    let Got::Some(image) = read::<Image>(rx, keys, &IMAGES, &id_key(id))? else {
        return Ok(None);
    };
    let mut work = [const { None }; 3];
    for task in Task::ALL {
        let mut key = id_key(id).to_vec();
        key.push(task.number());
        if let Got::Some(found) = read::<Work>(rx, keys, &WORK, &key)? {
            work[usize::from(task.number())] = Some(found);
        }
    }
    let mut work = work.map(|w| w.unwrap_or_else(Work::waiting));
    let text = text(rx, keys, id)?;
    // The text of a PDF that was not stored composed is read once more.
    let again = !composed && image.path.to_ascii_lowercase().ends_with(".pdf");
    if matches!(text, Got::Bad) || again {
        crate::work::anew(&mut work[0]);
    }
    let text = match text {
        Got::Some(text) => Some(text),
        Got::None | Got::Bad => None,
    };
    Ok(Some(Stored { image, work, text }))
}
