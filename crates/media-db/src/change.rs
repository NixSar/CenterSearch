//! A change of what is stored: written whole or not at all.

use std::collections::HashMap;
use std::io;
use std::sync::Arc;

use redb::WriteTransaction;
use zeroize::Zeroizing;

use crate::blocks::{self, At, Block, MEMBERS, member};
use crate::crypt::Keys;
use crate::ids::bit;
use crate::images::{drop_tags, drop_vectors};
use crate::packed::pack;
use crate::records::{FileRecord, Image, Task, TextRecord, Work, WorkState};
use crate::search::TextOf;
use crate::store::{
    CATS, DELETED_KEY, FILES, Got, META, PATHS, Reads, SEARCH, TAGS, TEXT, Tab, Unlocked, del,
    id_key, id_of, put,
};
use crate::words::Changes;
use crate::work::anew;

/// Blocks held open during a change; with more they are written.
const HELD: usize = 512;

struct Held {
    block: Block,
    changed: bool,
}

pub(crate) struct Write<'a> {
    pub tx: WriteTransaction,
    pub un: &'a mut Unlocked,
    keys: Arc<Keys>,
    held: HashMap<(u8, At), Held>,
    stands: Vec<(u64, u8, Option<u8>)>,
    /// Files whose text is stored in part, by the kind of work that reads
    /// them, or no longer.
    cut: Vec<(u64, Option<u8>)>,
    /// Files, and what their text is.
    text_of: Vec<(u64, TextOf)>,
    /// The files whose text is another now.
    texts: Changes,
    /// Records of a file are gone.
    deleted: bool,
}

fn tab_of(n: u8) -> &'static Tab {
    [&FILES, &TEXT]
        .into_iter()
        .find(|tab| tab.n == n)
        .unwrap_or(&SEARCH)
}

impl<'a> Write<'a> {
    pub(crate) fn new(tx: WriteTransaction, un: &'a mut Unlocked) -> Self {
        Self {
            tx,
            keys: un.keys.clone(),
            un,
            held: HashMap::new(),
            stands: Vec::new(),
            cut: Vec::new(),
            text_of: Vec::new(),
            texts: Changes::new(),
            deleted: false,
        }
    }

    /// Where a kind of work stands for a file after this change.
    fn stands(&mut self, id: u64, task: u8, state: Option<u8>) {
        self.stands.push((id, task, state));
    }

    /// The text of these files of a group is another now; `there`: there
    /// is one.
    fn text_changed(&mut self, group: u64, files: u64, there: bool) {
        let (changed, has) = self.texts.entry(group).or_default();
        *changed |= files;
        *has &= !files;
        if there {
            *has |= files;
        }
    }

    fn write_held(&mut self) -> io::Result<()> {
        for ((n, at), held) in self.held.drain() {
            if held.changed {
                blocks::save(&self.tx, &self.keys, tab_of(n), at, &held.block)?;
            }
        }
        Ok(())
    }

    pub(crate) fn commit(mut self) -> io::Result<()> {
        self.write_held()?;
        if self.deleted {
            put(&self.tx, META, DELETED_KEY, &[])?;
        }
        self.un.words.write(&self.tx, &self.keys, &self.texts)?;
        self.tx.commit().map_err(io::Error::other)?;
        self.un.words.take(&self.texts);
        for (id, task, state) in self.stands {
            for old in WorkState::ALL {
                self.un.queue.remove(&(task, old.number(), id));
            }
            if let Some(state) = state {
                self.un.queue.insert((task, state, id));
            }
        }
        for (id, reading) in self.cut {
            match reading {
                Some(task) => self.un.cut.insert(id, task),
                None => self.un.cut.remove(&id),
            };
        }
        for (id, of) in self.text_of {
            self.un.read_as_documents.put(id, !of.ocr);
            self.un.documents.put(id, of.document);
        }
        Ok(())
    }

    /// The block as this change has it. One that is refused is removed with
    /// what cannot be read without it.
    fn block(&mut self, tab: &'static Tab, at: At) -> io::Result<&mut Held> {
        let key = (tab.n, at);
        if !self.held.contains_key(&key) {
            if self.held.len() >= HELD {
                self.write_held()?;
            }
            let block = match blocks::load(&self.tx, &self.keys, tab, at)? {
                Got::Some(block) => block,
                Got::None => Block::new(),
                Got::Bad => {
                    if tab.n == FILES.n {
                        self.forget_group(at.group)?;
                    } else {
                        self.refuse_text(at)?;
                    }
                    Block::new()
                }
            };
            let changed = false;
            self.held.insert(key, Held { block, changed });
        }
        self.held
            .get_mut(&key)
            .ok_or_else(|| io::Error::other("a block is not there"))
    }

    /// Removes a block, whatever it holds.
    fn remove_block(&mut self, tab: &'static Tab, at: At) -> io::Result<()> {
        self.held.remove(&(tab.n, at));
        blocks::save(&self.tx, &self.keys, tab, at, &Block::new())
    }

    fn set(
        &mut self,
        tab: &'static Tab,
        at: At,
        id: u64,
        entry: Option<Zeroizing<Vec<u8>>>,
    ) -> io::Result<()> {
        let held = self.block(tab, at)?;
        match entry {
            Some(entry) => {
                held.block.insert(member(id), entry);
                held.changed = true;
            }
            None => held.changed |= held.block.remove(&member(id)).is_some(),
        }
        Ok(())
    }

    /// The files of a group whose block is refused are not known any more:
    /// the next look at the folders takes them for new.
    pub(crate) fn forget_group(&mut self, group: u64) -> io::Result<()> {
        self.deleted = true;
        self.held.retain(|(_, at), _| at.group != group);
        self.text_changed(group, u64::MAX, false);
        let (from, to) = blocks::group_range(group);
        for tab in [&FILES, &TEXT, &SEARCH] {
            for (key, _) in self.tx.range(tab.def, &from, &to)? {
                del(&self.tx, tab.def, &key)?;
            }
        }
        let ours = |id: Option<u64>| id.is_some_and(|id| id / MEMBERS == group);
        for (tag, id) in self.tx.range(PATHS, &[], &[u8::MAX; 17])? {
            if ours(id_of(&id)) {
                del(&self.tx, PATHS, &tag)?;
            }
        }
        for key in self.tx.keys(CATS.def)? {
            if ours(key.get(32..).and_then(id_of)) {
                del(&self.tx, CATS.def, &key)?;
            }
        }
        for n in 0..MEMBERS as u8 {
            let id = blocks::id(group, n);
            del(&self.tx, TAGS.def, &id_key(id))?;
            crate::images::drop_description(&self.tx, id)?;
            drop_vectors(&self.tx, id)?;
            self.unmark(id);
        }
        Ok(())
    }

    /// The text of a refused block is removed, and its files are read
    /// again.
    pub(crate) fn refuse_text(&mut self, at: At) -> io::Result<()> {
        self.remove_block(&TEXT, at)?;
        self.remove_block(&SEARCH, at)?;
        let ids = match at.file() {
            Some(id) => vec![id],
            None => self.members(at.group)?,
        };
        for id in ids {
            if at.file().is_none() && self.is_alone(id)? {
                continue;
            }
            self.text_changed(at.group, bit(id), false);
            let read = self
                .file(id)?
                .is_some_and(|f| f.work(Task::Ocr).state == WorkState::Done);
            if read {
                self.mark(id, Task::Ocr, anew)?;
            }
        }
        Ok(())
    }

    /// The text of a file is refused, wherever it is.
    pub(crate) fn refuse_text_of(&mut self, id: u64) -> io::Result<()> {
        let at = if self.is_alone(id)? {
            At::alone(id)
        } else {
            At::shared(id)
        };
        self.refuse_text(at)?;
        if self.known(id)? {
            self.mark(id, Task::Ocr, anew)?;
        }
        Ok(())
    }

    /// Whether the text of a file has a block for itself.
    fn is_alone(&self, id: u64) -> io::Result<bool> {
        let at = At::alone(id);
        for tab in [&TEXT, &SEARCH] {
            let held = self.held.get(&(tab.n, at));
            let there = match held {
                Some(held) => !held.block.is_empty(),
                None => blocks::is_there(&self.tx, tab, at)?,
            };
            if there {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn members(&mut self, group: u64) -> io::Result<Vec<u64>> {
        let held = self.block(&FILES, At::shared(blocks::id(group, 0)))?;
        Ok(held.block.keys().map(|n| blocks::id(group, *n)).collect())
    }

    pub(crate) fn known(&mut self, id: u64) -> io::Result<bool> {
        let held = self.block(&FILES, At::shared(id))?;
        Ok(held.block.contains_key(&member(id)))
    }

    pub(crate) fn file(&mut self, id: u64) -> io::Result<Option<FileRecord>> {
        let held = self.block(&FILES, At::shared(id))?;
        let entry = held.block.get(&member(id));
        Ok(entry.and_then(|entry| FileRecord::of_bytes(entry)))
    }

    pub(crate) fn put_file(&mut self, id: u64, record: &FileRecord) -> io::Result<()> {
        let entry = record.to_bytes().map_err(io::Error::other)?;
        let cut = record.cut.then(|| record.reading().number());
        self.cut.push((id, cut));
        self.text_of.push((id, record.text_of()));
        self.set(&FILES, At::shared(id), id, Some(Zeroizing::new(entry)))
    }

    /// Another path, size or time for a file, new or known; its work stays.
    pub(crate) fn put_image(&mut self, id: u64, image: &Image) -> io::Result<()> {
        let file = match self.file(id)? {
            Some(file) => FileRecord {
                image: image.clone(),
                ..file
            },
            None => FileRecord::new(image.clone()),
        };
        self.put_file(id, &file)
    }

    /// Whether a file is read as a document. The work of reading it stands
    /// where it stood.
    pub(crate) fn read_as(&mut self, id: u64, documents: bool) -> io::Result<()> {
        if let Some(file) = self.file(id)?
            && file.documents != documents
        {
            self.unmark(id);
            self.put_file(id, &FileRecord { documents, ..file })?;
            for task in Task::ALL {
                self.mark(id, task, |_| {})?;
            }
        }
        Ok(())
    }

    /// The files that pass, with their numbers.
    pub(crate) fn files(
        &mut self,
        mut wanted: impl FnMut(u64, &FileRecord) -> bool,
    ) -> io::Result<Vec<(u64, Image)>> {
        // What this change has not written yet is seen in its blocks.
        self.write_held()?;
        let mut groups = Vec::new();
        for key in self.tx.keys(FILES.def)? {
            if let Some(at) = At::of_key(&key)
                && groups.last() != Some(&at.group)
            {
                groups.push(at.group);
            }
        }
        let mut out = Vec::new();
        for group in groups {
            for id in self.members(group)? {
                if let Some(file) = self.file(id)?
                    && wanted(id, &file)
                {
                    out.push((id, file.image));
                }
            }
        }
        Ok(out)
    }

    /// Changes where a kind of work stands for a file. Work that is not
    /// written is waiting.
    pub(crate) fn mark(
        &mut self,
        id: u64,
        task: Task,
        change: impl FnOnce(&mut Work),
    ) -> io::Result<Work> {
        let Some(mut file) = self.file(id)? else {
            return Ok(Work::waiting());
        };
        let mut work = file.work(task);
        change(&mut work);
        file.set_work(task, work.clone());
        self.put_file(id, &file)?;
        if let Some(task) = file.own(task) {
            self.stands(id, task.number(), Some(work.state.number()));
        }
        Ok(work)
    }

    pub(crate) fn unmark(&mut self, id: u64) {
        for task in Task::ALL.into_iter().chain([Task::Text]) {
            self.stands(id, task.number(), None);
        }
        self.cut.push((id, None));
        let nothing = TextOf {
            ocr: true,
            document: false,
        };
        self.text_of.push((id, nothing));
    }

    pub(crate) fn put_text(&mut self, id: u64, record: &TextRecord) -> io::Result<()> {
        let (copy, kept) = pack(record);
        let kept = Zeroizing::new(postcard::to_stdvec(&kept).map_err(io::Error::other)?);
        let copy = Zeroizing::new(copy.into_bytes());
        let mut places = [At::shared(id), At::alone(id)];
        if copy.len().max(kept.len()) >= blocks::ALONE_FROM {
            places.reverse();
        }
        let [place, other] = places;
        // A refused block takes its other half with it: both are looked at
        // before either is changed.
        for at in [place, other] {
            if at == place || at.file().is_none() || self.is_alone(id)? {
                self.block(&TEXT, at)?;
                self.block(&SEARCH, at)?;
                self.block(&TEXT, at)?;
            }
        }
        if other.file().is_none() || self.is_alone(id)? {
            self.set(&TEXT, other, id, None)?;
            self.set(&SEARCH, other, id, None)?;
        }
        self.set(&TEXT, place, id, Some(kept))?;
        self.text_changed(id / MEMBERS, bit(id), !copy.is_empty());
        self.set(&SEARCH, place, id, (!copy.is_empty()).then_some(copy))
    }

    pub(crate) fn drop_text(&mut self, id: u64) -> io::Result<()> {
        self.deleted = true;
        self.text_changed(id / MEMBERS, bit(id), false);
        if self.is_alone(id)? {
            self.remove_block(&TEXT, At::alone(id))?;
            self.remove_block(&SEARCH, At::alone(id))?;
        }
        self.block(&TEXT, At::shared(id))?;
        self.set(&SEARCH, At::shared(id), id, None)?;
        self.set(&TEXT, At::shared(id), id, None)
    }

    /// Removes a file and everything kept for it.
    pub(crate) fn erase(&mut self, id: u64) -> io::Result<()> {
        if let Some(file) = self.file(id)? {
            let tag = self.keys.path_tag(&file.image.path);
            if self.tx.get(PATHS, &tag)?.as_deref().and_then(id_of) == Some(id) {
                del(&self.tx, PATHS, &tag)?;
            }
        }
        self.drop_text(id)?;
        let keys = self.keys.clone();
        drop_tags(&self.tx, &keys, id)?;
        drop_vectors(&self.tx, id)?;
        self.set(&FILES, At::shared(id), id, None)?;
        self.unmark(id);
        Ok(())
    }
}
