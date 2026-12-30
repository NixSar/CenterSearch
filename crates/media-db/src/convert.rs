//! The conversion of a store of format 2: everything is copied into a new
//! file beside it, looked at again there, and the new file takes the place
//! of the old one in one step. Cut short, it begins again from the old one.

use std::fs;
use std::io;
use std::path::Path;
use std::sync::PoisonError;
use std::sync::atomic::Ordering;

use redb::{Database, ReadTransaction};

use crate::blocks::Blocks;
use crate::change::Write;
use crate::crypt::Keys;
use crate::old::{self, Stored};
use crate::records::{FileRecord, Task, TextRecord};
use crate::store::{
    CATS, Def, Got, HEAD_KEY, META, MediaDb, NEXT_KEY, PATHS, Reads, TAGS, VECTORS, id_key, id_of,
    other, put,
};
use crate::{Error, Result};

/// Files copied in one change.
const BATCH: usize = 1024;

/// Told how many files are done and of how many; false ends it.
pub type Report<'a> = &'a dyn Fn(u64, u64) -> bool;

fn near(a: &TextRecord, b: &TextRecord) -> bool {
    // A place is kept to the 65,535th of the picture.
    let close = |a: f32, b: f32| (a - b).abs() < 1.0 / 65_000.0;
    a.model == b.model
        && a.text == b.text
        && a.boxes.len() == b.boxes.len()
        && a.boxes.iter().zip(&b.boxes).all(|(a, b)| {
            a.text == b.text
                && close(a.x, b.x)
                && close(a.y, b.y)
                && close(a.width, b.width)
                && close(a.height, b.height)
        })
}

fn put_stored(w: &mut Write<'_>, keys: &Keys, id: u64, stored: &Stored) -> io::Result<()> {
    let tag = keys.path_tag(&stored.image.path);
    put(&w.tx, PATHS, &tag, &id_key(id))?;
    let mut file = FileRecord::new(stored.image.clone());
    for (task, work) in Task::ALL.into_iter().zip(&stored.work) {
        file.set_work(task, work.clone());
    }
    w.put_file(id, &file)?;
    match &stored.text {
        Some(text) => w.put_text(id, text),
        None => Ok(()),
    }
}

/// The rows of a table as they are: both formats keep them the same way.
fn copy_rows(from: &ReadTransaction, w: &Write<'_>, def: Def) -> io::Result<()> {
    let keys = match from.keys(def) {
        Ok(keys) => keys,
        // An old file that never had one.
        Err(_) => return Ok(()),
    };
    for key in keys {
        if let Some(value) = from.get(def, &key)? {
            put(&w.tx, def, &key, &value)?;
        }
    }
    Ok(())
}

/// Copies what `from` holds into the new store and looks at it there.
pub(crate) fn copy(from: &Database, to: &MediaDb, keys: &Keys, report: Report<'_>) -> Result<()> {
    let rx = from.begin_read().map_err(other)?;
    let head = rx.get(META, HEAD_KEY)?.ok_or(Error::Unreadable)?;
    let composed = rx.get(META, old::TEXTS_KEY)?.is_some();
    let ids: Vec<u64> = rx
        .keys(old::IMAGES.def)?
        .iter()
        .filter_map(|key| id_of(key))
        .collect();
    // Each file is met twice.
    let total = ids.len() as u64 * 2;
    let mut done = 0;

    to.open_with(keys.data())?;
    for batch in ids.chunks(BATCH) {
        if !report(done, total) {
            return Err(Error::Stopped);
        }
        let (mut writing, mut guard) = to.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = to.begin(un)?;
        for id in batch {
            if let Some(stored) = old::stored(&rx, keys, *id, composed)? {
                put_stored(&mut w, keys, *id, &stored)?;
            }
        }
        w.commit()?;
        drop(guard);
        to.force(&mut writing)?;
        done += batch.len() as u64;
    }
    {
        let (mut writing, mut guard) = to.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let w = to.begin(un)?;
        for def in [TAGS.def, CATS.def, VECTORS.def] {
            copy_rows(&rx, &w, def)?;
        }
        if let Some(next) = rx.get(META, NEXT_KEY)? {
            put(&w.tx, META, NEXT_KEY, &next)?;
        }
        put(&w.tx, META, HEAD_KEY, &head)?;
        w.commit()?;
        drop(guard);
        to.force(&mut writing)?;
    }
    to.describe_again()?;

    let mut new = Blocks::new(to.reader()?, to.keys()?);
    for (n, id) in ids.iter().enumerate() {
        if n % BATCH == 0 && !report(done + n as u64, total) {
            return Err(Error::Stopped);
        }
        let Some(stored) = old::stored(&rx, keys, *id, composed)? else {
            continue;
        };
        let file = match new.file(*id)? {
            Got::Some(file) => file,
            Got::None | Got::Bad => return Err(Error::Unreadable),
        };
        let text = match new.text(*id)? {
            Got::Some(text) => Some(text),
            Got::None => None,
            Got::Bad => return Err(Error::Unreadable),
        };
        let same = match (&stored.text, &text) {
            (Some(a), Some(b)) => near(a, b),
            (None, None) => true,
            _ => false,
        };
        let work = Task::ALL.map(|task| file.work(task));
        if !same || file.image != stored.image || work != stored.work {
            return Err(Error::Unreadable);
        }
    }
    Ok(())
}

impl MediaDb {
    /// Whether an unlocked store waits for its conversion. It is locked
    /// until that is done.
    pub fn to_convert(&self) -> bool {
        self.old.load(Ordering::Relaxed) && self.waiting_key().is_some()
    }

    /// Converts a store of format 2 that was unlocked; it is open
    /// afterwards. On an error the old file is as it was.
    pub fn convert(&self, report: Report<'_>) -> Result<()> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let keys = self.waiting_key().ok_or(Error::Locked)?;
        let path = self.path.as_ref().ok_or(Error::Unreadable)?;
        let new = new_path(path);
        remove(&new)?;
        let go_on = |done, total| self.waiting_key().is_some() && report(done, total);
        let copied = Self::at(&new).and_then(|to| {
            let file = self.file.read().unwrap_or_else(PoisonError::into_inner);
            copy(&file, &to, &keys, &go_on)?;
            drop(file);
            to.flush()?;
            to.shrink()?;
            Ok(())
        });
        if let Err(e) = copied {
            let _ = remove(&new);
            return Err(e);
        }
        // Locked meanwhile, the converted file takes its place all the same.
        // Nobody finds it locked in between.
        let mut state = self.guard();
        self.replace_with(&new)?;
        let mut waits = self.waits.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(keys) = waits.take() {
            *state = Some(self.enter(Keys::new(keys.data().clone()))?);
        }
        Ok(())
    }
}

pub(crate) fn new_path(path: &Path) -> std::path::PathBuf {
    path.with_extension("redb.new")
}

pub(crate) fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "convert_tests.rs"]
mod tests;
