//! Images and what is kept for each: text, categories, vectors.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io;

use core_protocol::message::{ImageId, MAX_LABEL, MAX_WORK_TEXT};
use redb::{ReadTransaction, WriteTransaction};

use crate::blocks::{Blocks, Last};
use crate::change::Write;
use crate::crypt::Keys;
use crate::records::{
    FileRecord, Image, MAX_VECTORS, TagRecord, Task, TextRecord, VectorKind, VectorRecord, Work,
    WorkState,
};
use crate::store::{
    CATS, DESCRIBED, Def, Got, META, MediaDb, NEXT_KEY, PATHS, Reads, TAGS, VECTORS, del, id_key,
    id_of, put, read, write,
};
use crate::work::anew;
use crate::{Error, Result};

/// What a hash is of, beside a path (1): a category's name.
const CATEGORY: u8 = 3;

/// A hash, then an image number.
fn join(tag: [u8; 32], id: u64) -> [u8; 40] {
    let mut key = [0u8; 40];
    key[..32].copy_from_slice(&tag);
    key[32..].copy_from_slice(&id_key(id));
    key
}

/// What a file that moved has kept: its name, size and time.
fn sign(image: &Image) -> (String, u64, i64) {
    let name = image.path.rsplit(['/', '\\']).next();
    let name = name.unwrap_or(&image.path).to_owned();
    (name, image.size, image.modified)
}

pub(crate) fn category_tag(keys: &Keys, name: &str) -> [u8; 32] {
    keys.tag(CATEGORY, name.to_lowercase().as_bytes())
}

pub(crate) fn category_range(keys: &Keys, name: &str) -> ([u8; 40], [u8; 40]) {
    let tag = category_tag(keys, name);
    (join(tag, 0), join(tag, u64::MAX))
}

/// The key of one of an image's vectors.
pub(crate) fn vector_key(id: u64, which: u8) -> [u8; 9] {
    let mut key = [0u8; 9];
    key[..8].copy_from_slice(&id_key(id));
    key[8] = which;
    key
}

/// Whether the path is inside the folder.
pub fn under(path: &str, folder: &str) -> bool {
    let folder = folder.trim_end_matches(['/', '\\']);
    let Some(head) = path.get(..folder.len()) else {
        return false;
    };
    let same = if cfg!(windows) {
        head.eq_ignore_ascii_case(folder)
    } else {
        head == folder
    };
    let next = path.as_bytes().get(folder.len());
    same && (next == Some(&b'/') || (cfg!(windows) && next == Some(&b'\\')))
}

fn sealed_put(
    tx: &WriteTransaction,
    keys: &Keys,
    n: u8,
    def: Def,
    key: &[u8],
    plain: &[u8],
) -> io::Result<()> {
    put(tx, def, key, &keys.seal(n, key, plain)?)
}

fn describe(tx: &WriteTransaction, keys: &Keys, id: u64, record: &TagRecord) -> io::Result<()> {
    if record.description.is_empty() {
        return Ok(());
    }
    let copy = crate::search::fold_text(&record.description);
    sealed_put(
        tx,
        keys,
        DESCRIBED.n,
        DESCRIBED.def,
        &id_key(id),
        copy.as_bytes(),
    )
}

/// Removes an image's categories and description.
pub(crate) fn drop_tags(tx: &WriteTransaction, keys: &Keys, id: u64) -> io::Result<()> {
    match read::<TagRecord>(tx, keys, &TAGS, &id_key(id))? {
        Got::Some(record) => {
            for c in &record.categories {
                del(tx, CATS.def, &join(category_tag(keys, &c.category), id))?;
            }
        }
        // Its names cannot be read: every category row of the image goes.
        Got::Bad => {
            for key in tx.keys(CATS.def)? {
                if key.get(32..).and_then(id_of) == Some(id) {
                    del(tx, CATS.def, &key)?;
                }
            }
        }
        Got::None => {}
    }
    del(tx, TAGS.def, &id_key(id))?;
    drop_description(tx, id)
}

pub(crate) fn drop_description(tx: &WriteTransaction, id: u64) -> io::Result<()> {
    del(tx, DESCRIBED.def, &id_key(id))
}

fn vector_rows(from: &impl Reads, id: u64) -> io::Result<Vec<(Vec<u8>, Vec<u8>)>> {
    from.range(VECTORS.def, &vector_key(id, 0), &vector_key(id, u8::MAX))
}

pub(crate) fn drop_vectors(tx: &WriteTransaction, id: u64) -> io::Result<()> {
    for (key, _) in vector_rows(tx, id)? {
        del(tx, VECTORS.def, &key)?;
    }
    Ok(())
}

fn done(model: &str) -> impl FnOnce(&mut Work) + '_ {
    move |work| {
        work.state = WorkState::Done;
        work.model = model.to_string();
        work.reason.clear();
    }
}

/// One look over the images of the folders worked on: each image is shown
/// with `see`, then `finish` stores what was found.
pub struct Pass<'a> {
    db: &'a MediaDb,
    seen: HashSet<u64>,
    fresh: Vec<Image>,
    changed: Vec<(u64, Image)>,
    /// Files read as documents from here on, or no longer.
    read_as: Vec<(u64, bool)>,
    documents: HashSet<String>,
    /// Kinds of reading whose files stay as they are when they are not seen.
    left: Vec<Task>,
    /// Folders whose files stay as they are when they are not seen.
    kept: Vec<String>,
    places: Option<Vec<String>>,
    last: Last,
}

/// What a pass found.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PassEnd {
    pub added: u64,
    pub changed: u64,
    pub moved: u64,
    pub removed: u64,
}

impl Pass<'_> {
    /// The drives and folders of the index: an image in none of them is
    /// taken as gone too.
    pub fn only_in(&mut self, places: Vec<String>) {
        self.places = Some(places);
    }

    /// Files read by this kind of work are not taken as gone when they were
    /// not seen: nothing reads them now.
    pub fn leave(&mut self, reading: Task) {
        self.left.push(reading);
    }

    /// Files in these folders are not taken as gone when they were not seen,
    /// also where the folders of [`Self::finish`] hold them.
    pub fn keep(&mut self, folders: Vec<String>) {
        self.kept = folders;
    }

    /// A file that is not read now, as it is still being changed: what is
    /// known of it stays, and a new one waits for a later pass.
    pub fn wait(&mut self, path: &str) -> Result<()> {
        let tag = self.db.keys()?.path_tag(path);
        let id = self.db.reader()?.get(PATHS, &tag)?;
        self.seen.extend(id.as_deref().and_then(id_of));
        Ok(())
    }

    pub fn see(&mut self, image: &Image) -> Result<()> {
        self.look(image, false)
    }

    /// [`Self::see`] for a file that is read as a document ([`Task::Text`]).
    /// One that OCR has read stays as it is until it changes.
    pub fn see_document(&mut self, image: &Image) -> Result<()> {
        self.look(image, true)
    }

    fn look(&mut self, image: &Image, documents: bool) -> Result<()> {
        image.check().map_err(Error::Refused)?;
        let keys = self.db.keys()?;
        let rx = self.db.reader()?;
        let tag = keys.path_tag(&image.path);
        let Some(id) = rx.get(PATHS, &tag)?.as_deref().and_then(id_of) else {
            self.fresh.push(image.clone());
            if documents {
                self.documents.insert(image.path.clone());
            }
            return Ok(());
        };
        if !self.seen.insert(id) {
            return Ok(());
        }
        let mut blocks = Blocks::with(rx, keys, std::mem::take(&mut self.last));
        let same = |got: Got<FileRecord>| match got {
            Got::Some(old) if old.image == *image => Some(old),
            _ => None,
        };
        let mut unchanged = same(blocks.file(id)?);
        if unchanged.is_none() {
            // The block may have been read before this file was added.
            blocks.forget_last();
            unchanged = same(blocks.file(id)?);
        }
        self.last = blocks.into_last();
        match unchanged {
            Some(old) => {
                let read = documents && old.work(Task::Ocr).state == WorkState::Done;
                if old.documents != documents && !read {
                    self.read_as.push((id, documents));
                }
            }
            None => {
                self.changed.push((id, image.clone()));
                if documents {
                    self.documents.insert(image.path.clone());
                }
            }
        }
        Ok(())
    }

    /// Stores the pass. With folders given, an image inside one of them
    /// that was not seen is removed; a new image with the file name, size
    /// and time of a removed one takes over its records.
    pub fn finish(self, folders: Option<&[String]>) -> Result<PassEnd> {
        let (mut writing, mut guard) = self.db.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.db.begin(un)?;
        let keys = w.un.keys.clone();
        let mut end = PassEnd::default();

        // What `see` read may have changed since: an image whose path no
        // longer leads to its number is new.
        let mut fresh: Vec<&Image> = self.fresh.iter().collect();
        for (id, image) in &self.changed {
            // Read first: a refused block takes the paths of its files
            // with it.
            let known = w.known(*id)?;
            let tag = keys.path_tag(&image.path);
            if !known || w.tx.get(PATHS, &tag)?.as_deref().and_then(id_of) != Some(*id) {
                fresh.push(image);
                continue;
            }
            w.put_image(*id, image)?;
            w.read_as(*id, self.documents.contains(&image.path))?;
            for task in Task::ALL {
                w.mark(*id, task, anew)?;
            }
            end.changed += 1;
        }

        for (id, documents) in &self.read_as {
            if w.known(*id)? {
                w.read_as(*id, *documents)?;
                w.mark(*id, Task::Ocr, anew)?;
            }
        }

        let mut gone: HashMap<u64, Image> = HashMap::new();
        // The files that are gone, by what a moved one keeps.
        let mut signs: HashMap<_, BTreeSet<u64>> = HashMap::new();
        if let Some(folders) = folders {
            let inside =
                |image: &Image, list: &[String]| list.iter().any(|f| under(&image.path, f));
            let places = self.places.as_deref();
            let missing = w.files(|id, file| {
                let image = &file.image;
                let left = self.left.contains(&file.reading());
                !self.seen.contains(&id)
                    && (!left && inside(image, folders) && !inside(image, &self.kept)
                        || places.is_some_and(|p| !inside(image, p)))
            })?;
            for (id, image) in missing {
                signs.entry(sign(&image)).or_default().insert(id);
                gone.insert(id, image);
            }
        }

        let stored = w.tx.get(META, NEXT_KEY)?;
        let mut next = stored.as_deref().and_then(id_of).unwrap_or(1);
        for image in fresh {
            let tag = keys.path_tag(&image.path);
            // Added since it was seen, by another pass: it is there.
            if let Some(id) = w.tx.get(PATHS, &tag)?.as_deref().and_then(id_of)
                && w.known(id)?
            {
                gone.remove(&id);
                continue;
            }
            let same = signs.get_mut(&sign(image));
            let taken = same.and_then(|ids| {
                std::iter::from_fn(|| ids.pop_first()).find(|id| gone.contains_key(id))
            });
            match taken {
                Some(id) => {
                    if let Some(old) = gone.remove(&id) {
                        del(&w.tx, PATHS, &keys.path_tag(&old.path))?;
                    }
                    put(&w.tx, PATHS, &tag, &id_key(id))?;
                    w.put_image(id, image)?;
                    let documents = self.documents.contains(&image.path);
                    let read = |f: FileRecord| f.work(Task::Ocr).state == WorkState::Done;
                    if !w.file(id)?.is_some_and(read) {
                        w.read_as(id, documents)?;
                    }
                    end.moved += 1;
                }
                None => {
                    // The stored next number is not trusted: a number in
                    // use is passed over, and the last one ends it.
                    while w.known(next)? {
                        next = next.checked_add(1).ok_or(Error::Unreadable)?;
                    }
                    let id = next;
                    next = next.checked_add(1).ok_or(Error::Unreadable)?;
                    put(&w.tx, PATHS, &tag, &id_key(id))?;
                    w.put_image(id, image)?;
                    w.read_as(id, self.documents.contains(&image.path))?;
                    for task in Task::ALL {
                        w.mark(id, task, anew)?;
                    }
                    end.added += 1;
                }
            }
        }

        for id in gone.into_keys() {
            w.erase(id)?;
            end.removed += 1;
        }
        put(&w.tx, META, NEXT_KEY, &id_key(next))?;
        w.commit()?;
        drop(guard);
        self.db.force(&mut writing)?;
        Ok(end)
    }
}

impl MediaDb {
    pub fn pass(&self) -> Pass<'_> {
        Pass {
            db: self,
            seen: HashSet::new(),
            fresh: Vec::new(),
            changed: Vec::new(),
            read_as: Vec::new(),
            left: Vec::new(),
            kept: Vec::new(),
            documents: HashSet::new(),
            places: None,
            last: Last::default(),
        }
    }

    pub fn id_of(&self, path: &str) -> Result<Option<ImageId>> {
        let keys = self.keys()?;
        let tag = keys.path_tag(path);
        Ok(self.reader()?.get(PATHS, &tag)?.as_deref().and_then(id_of))
    }

    pub fn image(&self, id: ImageId) -> Result<Option<Image>> {
        let keys = self.keys()?;
        match Blocks::new(self.reader()?, keys).file(id)? {
            Got::Some(file) => Ok(Some(file.image)),
            Got::None | Got::Bad => Ok(None),
        }
    }

    /// One change of an image that is known, written whole.
    pub(crate) fn alter(
        &self,
        id: ImageId,
        change: impl FnOnce(&mut Write<'_>, &Keys) -> Result<()>,
    ) -> Result<()> {
        let (_writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        if !w.known(id)? {
            // Its block may just have been refused and removed.
            w.commit()?;
            return Err(Error::NoImage);
        }
        let keys = w.un.keys.clone();
        change(&mut w, &keys)?;
        w.commit()?;
        Ok(())
    }

    /// A refused record is removed and its work waits again.
    pub(crate) fn refuse(&self, id: ImageId, tasks: &[Task]) -> Result<()> {
        let done = self.alter(id, |w, keys| {
            for task in tasks {
                match task {
                    Task::Ocr | Task::Text => w.refuse_text_of(id)?,
                    Task::Tag => drop_tags(&w.tx, keys, id)?,
                    Task::Faces => {}
                }
                w.mark(id, *task, anew)?;
            }
            Ok(())
        });
        match done {
            Err(Error::NoImage) => Ok(()),
            other => other,
        }
    }

    /// Stores the text read from an image; its reading is done.
    pub fn put_text(&self, id: ImageId, record: &TextRecord) -> Result<()> {
        self.put_read_text(id, record, Task::Ocr, false)
    }

    /// [`Self::put_text`] for the text `reading` gave; `cut`: the file has
    /// more text than this. A file that another kind of work reads by now
    /// keeps what it has.
    pub fn put_read_text(
        &self,
        id: ImageId,
        record: &TextRecord,
        reading: Task,
        cut: bool,
    ) -> Result<()> {
        record.check().map_err(Error::Refused)?;
        let mut composed = crate::search::composed(&record.text).into_owned();
        // Some letters are longer once composed.
        let cut = cut || composed.len() > MAX_WORK_TEXT;
        composed.truncate(composed.floor_char_boundary(MAX_WORK_TEXT));
        let record = &TextRecord {
            text: composed,
            ..record.clone()
        };
        record.check().map_err(Error::Refused)?;
        self.alter(id, |w, _| {
            let Some(file) = w.file(id)?.filter(|f| f.reading() == reading) else {
                return Ok(());
            };
            w.put_text(id, record)?;
            let text_of_document = reading == Task::Text;
            if (file.cut, file.text_of_document) != (cut, text_of_document) {
                let file = FileRecord {
                    cut,
                    text_of_document,
                    ..file
                };
                w.put_file(id, &file)?;
            }
            w.mark(id, Task::Ocr, done(&record.model))?;
            Ok(())
        })
    }

    /// For reading the texts of many files, best in the order of their
    /// numbers.
    pub fn texts(&self) -> Result<Texts<'_>> {
        let keys = self.keys()?;
        let blocks = Blocks::new(self.reader()?, keys);
        Ok(Texts { db: self, blocks })
    }

    pub fn text(&self, id: ImageId) -> Result<Option<TextRecord>> {
        self.texts()?.text(id)
    }

    /// Stores an image's categories and description; its tagging is done.
    pub fn put_tags(&self, id: ImageId, record: &TagRecord) -> Result<()> {
        record.check().map_err(Error::Refused)?;
        self.alter(id, |w, keys| {
            drop_tags(&w.tx, keys, id)?;
            write(&w.tx, keys, &TAGS, &id_key(id), record)?;
            for c in &record.categories {
                let key = join(category_tag(keys, &c.category), id);
                sealed_put(&w.tx, keys, CATS.n, CATS.def, &key, &c.score.to_be_bytes())?;
            }
            describe(&w.tx, keys, id, record)?;
            w.mark(id, Task::Tag, done(&record.model))?;
            Ok(())
        })
    }

    /// Writes the folded copy of every description anew.
    pub(crate) fn describe_again(&self) -> Result<()> {
        let ids: Vec<u64> = {
            let keys = self.reader()?.keys(TAGS.def)?;
            keys.iter().filter_map(|key| id_of(key)).collect()
        };
        for id in ids {
            self.alter(id, |w, keys| {
                if let Got::Some(record) = read::<TagRecord>(&w.tx, keys, &TAGS, &id_key(id))? {
                    describe(&w.tx, keys, id, &record)?;
                }
                Ok(())
            })
            .or_else(|e| {
                if matches!(e, Error::NoImage) {
                    Ok(())
                } else {
                    Err(e)
                }
            })?;
        }
        Ok(())
    }

    pub fn tags(&self, id: ImageId) -> Result<Option<TagRecord>> {
        let keys = self.keys()?;
        match read::<TagRecord>(&self.reader()?, &keys, &TAGS, &id_key(id))? {
            Got::Some(record) => Ok(Some(record)),
            Got::None => Ok(None),
            Got::Bad => {
                self.refuse(id, &[Task::Tag])?;
                Ok(None)
            }
        }
    }

    /// Stores an image's vectors of one kind in place of those it had.
    /// With faces, the search for faces is done.
    pub fn put_vectors(
        &self,
        id: ImageId,
        kind: VectorKind,
        model: &str,
        records: &[VectorRecord],
    ) -> Result<()> {
        if model.is_empty() || model.len() > MAX_LABEL {
            return Err(Error::Refused("the model's name"));
        }
        for record in records {
            record.check().map_err(Error::Refused)?;
            if record.kind != kind {
                return Err(Error::Refused("a vector's kind"));
            }
        }
        self.alter(id, |w, keys| {
            let mut all: Vec<VectorRecord> = Vec::new();
            let mut refused = false;
            for (key, sealed) in vector_rows(&w.tx, id)? {
                let kept = keys
                    .open(VECTORS.n, &key, &sealed)
                    .and_then(|plain| postcard::from_bytes::<VectorRecord>(&plain).ok());
                refused |= kept.is_none();
                all.extend(kept.filter(|record| record.kind != kind));
            }
            // A refused vector is gone with this write; the other kind's
            // work makes it again.
            if refused {
                let other = match kind {
                    VectorKind::Face => Task::Tag,
                    VectorKind::Image => Task::Faces,
                };
                w.mark(id, other, anew)?;
            }
            if all.len() + records.len() > MAX_VECTORS {
                return Err(Error::Refused("the number of vectors"));
            }
            all.extend_from_slice(records);
            drop_vectors(&w.tx, id)?;
            for (n, record) in all.iter().enumerate() {
                write(&w.tx, keys, &VECTORS, &vector_key(id, n as u8), record)?;
            }
            if kind == VectorKind::Face {
                w.mark(id, Task::Faces, done(model))?;
            }
            Ok(())
        })
    }

    pub fn vectors(&self, id: ImageId) -> Result<Vec<VectorRecord>> {
        let keys = self.keys()?;
        let mut out = Vec::new();
        for (key, sealed) in vector_rows(&self.reader()?, id)? {
            let record = keys
                .open(VECTORS.n, &key, &sealed)
                .and_then(|plain| postcard::from_bytes::<VectorRecord>(&plain).ok());
            match record {
                Some(record) => out.push(record),
                // Whichever work made it is done again.
                None => {
                    let fixed = self.alter(id, |w, _| {
                        drop_vectors(&w.tx, id)?;
                        w.mark(id, Task::Faces, anew)?;
                        w.mark(id, Task::Tag, anew)?;
                        Ok(())
                    });
                    match fixed {
                        // Rows of an image that is not known just go.
                        Err(Error::NoImage) => self.delete_image(id)?,
                        other => other?,
                    }
                    return Ok(Vec::new());
                }
            }
        }
        Ok(out)
    }

    pub fn delete_image(&self, id: ImageId) -> Result<()> {
        let (mut writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        w.erase(id)?;
        w.commit()?;
        // What is deleted is deleted on the disk at once.
        drop(guard);
        self.force(&mut writing)?;
        Ok(())
    }

    /// Folders that are at another place now, each with its old and its new
    /// one: the images in them keep their records. Gives how many.
    pub fn move_folders(&self, moves: &[(String, String)]) -> Result<u64> {
        let (mut writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        let keys = w.un.keys.clone();
        let within = |image: &Image| {
            let moves = moves.iter().filter(|(old, _)| under(&image.path, old));
            moves.max_by_key(|(old, _)| old.len())
        };
        let mut moved = w.files(|_, file| within(&file.image).is_some())?;
        for (_, image) in &mut moved {
            del(&w.tx, PATHS, &keys.path_tag(&image.path))?;
            if let Some((old, new)) = within(image) {
                let ends = |folder: &str| folder.trim_end_matches(['/', '\\']).len();
                image.path = format!("{}{}", &new[..ends(new)], &image.path[ends(old)..]);
            }
        }
        let mut count = 0;
        for (id, image) in moved {
            let tag = keys.path_tag(&image.path);
            // What is there from another drive is not there any more.
            if let Some(other) = w.tx.get(PATHS, &tag)?.as_deref().and_then(id_of) {
                w.erase(other)?;
                del(&w.tx, PATHS, &tag)?;
            }
            if image.check().is_err() {
                w.erase(id)?;
                continue;
            }
            put(&w.tx, PATHS, &tag, &id_key(id))?;
            w.put_image(id, &image)?;
            count += 1;
        }
        w.commit()?;
        drop(guard);
        self.force(&mut writing)?;
        Ok(count)
    }

    /// Deletes every image inside the folder that is in none of `except`;
    /// gives how many.
    pub fn delete_under(&self, folder: &str, except: &[String]) -> Result<u64> {
        let (mut writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        let gone = w.files(|_, file| {
            let image = &file.image;
            under(&image.path, folder) && !except.iter().any(|kept| under(&image.path, kept))
        })?;
        let count = gone.len() as u64;
        for (id, _) in gone {
            w.erase(id)?;
        }
        w.commit()?;
        drop(guard);
        self.force(&mut writing)?;
        Ok(count)
    }
}

/// Reads the texts of files; those next to each other are opened at once.
pub struct Texts<'a> {
    db: &'a MediaDb,
    blocks: Blocks<ReadTransaction>,
}

impl Texts<'_> {
    pub fn text(&mut self, id: ImageId) -> Result<Option<TextRecord>> {
        if self.db.locked() {
            return Err(Error::Locked);
        }
        match self.blocks.text(id)? {
            Got::Some(record) => Ok(Some(record)),
            Got::None => Ok(None),
            Got::Bad => {
                self.db.refuse(id, &[Task::Ocr])?;
                Ok(None)
            }
        }
    }
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
