//! Blocks: the entries of up to 64 files, compressed and sealed as one. A
//! long text has a block for itself. A sealed block is cut into pieces
//! that fill the pages of the file.

use std::collections::BTreeMap;
use std::io::{self, Read, Write as _};
use std::sync::Arc;

use flate2::Compression;
use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use redb::WriteTransaction;
use zeroize::Zeroizing;

use crate::crypt::Keys;
use crate::packed::{self, Kept};
use crate::records::{FileRecord, TextRecord};
use crate::store::{FILES, Got, Reads, SEARCH, TEXT, Tab, del, put};

/// The files of a block have numbers next to each other.
pub(crate) const MEMBERS: u64 = 64;
/// In the place of a member in the key of a block of several.
const SHARED: u8 = 0xFF;
/// Two and their keys fill a page of 4096 bytes.
const PIECE: usize = 1900;
/// An entry longer than this has a block for itself.
pub(crate) const ALONE_FROM: usize = 4096;
/// More than a block ever holds.
const MAX_BLOCK: usize = 64 * 1024 * 1024;

/// Which block: that of a group of files, or that of one of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct At {
    pub group: u64,
    member: u8,
}

impl At {
    pub(crate) fn shared(id: u64) -> Self {
        Self {
            group: id / MEMBERS,
            member: SHARED,
        }
    }

    pub(crate) fn alone(id: u64) -> Self {
        Self {
            group: id / MEMBERS,
            member: member(id),
        }
    }

    /// The one file it is of.
    pub(crate) fn file(self) -> Option<u64> {
        (self.member != SHARED).then(|| id(self.group, self.member))
    }

    pub(crate) fn key(self) -> [u8; 9] {
        let mut key = [self.member; 9];
        key[..8].copy_from_slice(&self.group.to_be_bytes());
        key
    }

    pub(crate) fn of_key(key: &[u8]) -> Option<Self> {
        Some(Self {
            group: u64::from_be_bytes(key.get(..8)?.try_into().ok()?),
            member: *key.get(8)?,
        })
    }

    fn piece(self, n: u16) -> [u8; 11] {
        let mut key = [0; 11];
        key[..9].copy_from_slice(&self.key());
        key[9..].copy_from_slice(&n.to_be_bytes());
        key
    }
}

pub(crate) fn member(id: u64) -> u8 {
    (id % MEMBERS) as u8
}

pub(crate) fn id(group: u64, member: u8) -> u64 {
    group
        .saturating_mul(MEMBERS)
        .saturating_add(u64::from(member))
}

/// The keys of every piece of a group's blocks.
pub(crate) fn group_range(group: u64) -> ([u8; 8], [u8; 12]) {
    let mut to = [0xFF; 12];
    to[..8].copy_from_slice(&group.to_be_bytes());
    (group.to_be_bytes(), to)
}

/// The entries of a block, by member.
pub(crate) type Block = BTreeMap<u8, Zeroizing<Vec<u8>>>;

/// The members with their lengths, then the entries.
fn joined(block: &Block) -> Zeroizing<Vec<u8>> {
    let total: usize = block.values().map(|e| e.len() + 5).sum();
    let mut out = Zeroizing::new(Vec::with_capacity(total + 1));
    out.push(block.len() as u8);
    for (member, entry) in block {
        out.push(*member);
        out.extend_from_slice(&(entry.len() as u32).to_be_bytes());
    }
    for entry in block.values() {
        out.extend_from_slice(entry);
    }
    out
}

/// Each member with its entry, as `joined` wrote them.
fn entries(joined: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let (&count, rest) = joined.split_first()?;
    let (heads, mut rest) = rest.split_at_checked(usize::from(count) * 5)?;
    let mut out = Vec::with_capacity(usize::from(count));
    for [member, len @ ..] in heads.as_chunks::<5>().0 {
        let len = u32::from_be_bytes(*len);
        let (entry, after) = rest.split_at_checked(len as usize)?;
        out.push((*member, entry));
        rest = after;
    }
    Some(out)
}

fn squeezed(plain: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let mut out = Vec::with_capacity(plain.len() / 2 + 64);
    out.extend_from_slice(&(plain.len() as u32).to_be_bytes());
    let mut encoder = DeflateEncoder::new(out, Compression::new(3));
    encoder.write_all(plain)?;
    Ok(Zeroizing::new(encoder.finish()?))
}

fn unsqueezed(packed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let (len, packed) = packed.split_at_checked(4)?;
    let len = u32::from_be_bytes(len.try_into().ok()?) as usize;
    if len > MAX_BLOCK {
        return None;
    }
    let mut out = Zeroizing::new(vec![0; len]);
    let mut decoder = DeflateDecoder::new(packed);
    decoder.read_exact(&mut out).ok()?;
    Some(out)
}

/// The entries of a sealed block.
pub(crate) struct Opened(Zeroizing<Vec<u8>>);

impl Opened {
    /// Nothing when the block was changed, moved or cut.
    pub(crate) fn of(keys: &Keys, tab: &Tab, at: At, sealed: &[u8]) -> Option<Self> {
        let plain = unsqueezed(&keys.open(tab.n, &at.key(), sealed)?)?;
        entries(&plain)?;
        Some(Self(plain))
    }

    pub(crate) fn entries(&self) -> Vec<(u8, &[u8])> {
        entries(&self.0).unwrap_or_default()
    }

    fn block(&self) -> Block {
        self.entries()
            .into_iter()
            .map(|(member, entry)| (member, Zeroizing::new(entry.to_vec())))
            .collect()
    }
}

pub(crate) fn load(from: &impl Reads, keys: &Keys, tab: &Tab, at: At) -> io::Result<Got<Block>> {
    let mut sealed = Vec::new();
    for (_, piece) in from.range(tab.def, &at.piece(0), &at.piece(u16::MAX))? {
        sealed.extend(piece);
    }
    if sealed.is_empty() {
        return Ok(Got::None);
    }
    Ok(match Opened::of(keys, tab, at, &sealed) {
        Some(opened) => Got::Some(opened.block()),
        None => Got::Bad,
    })
}

/// Whether there is such a block.
pub(crate) fn is_there(from: &impl Reads, tab: &Tab, at: At) -> io::Result<bool> {
    Ok(from.get(tab.def, &at.piece(0))?.is_some())
}

/// Writes the block in place of the one there; one without entries goes.
pub(crate) fn save(
    tx: &WriteTransaction,
    keys: &Keys,
    tab: &Tab,
    at: At,
    block: &Block,
) -> io::Result<()> {
    let mut pieces = 0;
    if !block.is_empty() {
        let sealed = keys.seal(tab.n, &at.key(), &squeezed(&joined(block))?)?;
        for piece in sealed.chunks(PIECE) {
            put(tx, tab.def, &at.piece(pieces), piece)?;
            pieces = pieces
                .checked_add(1)
                .ok_or_else(|| io::Error::other("a block is too long"))?;
        }
    }
    for (key, _) in tx.range(tab.def, &at.piece(pieces), &at.piece(u16::MAX))? {
        del(tx, tab.def, &key)?;
    }
    Ok(())
}

/// The last block read of each table.
pub(crate) type Last = [Option<(At, Block)>; 3];

/// Reads entries; those of one block one after the other open it once.
pub(crate) struct Blocks<R> {
    from: R,
    keys: Arc<Keys>,
    last: Last,
}

fn slot(tab: &Tab) -> usize {
    match tab.n {
        n if n == FILES.n => 0,
        n if n == TEXT.n => 1,
        _ => 2,
    }
}

impl<R: Reads> Blocks<R> {
    pub(crate) fn new(from: R, keys: Arc<Keys>) -> Self {
        Self::with(from, keys, Last::default())
    }

    pub(crate) fn with(from: R, keys: Arc<Keys>, last: Last) -> Self {
        Self { from, keys, last }
    }

    pub(crate) fn into_last(self) -> Last {
        self.last
    }

    /// Every block is read anew from here on.
    pub(crate) fn forget_last(&mut self) {
        self.last = Last::default();
    }

    fn block(&mut self, tab: &Tab, at: At) -> io::Result<Got<&Block>> {
        let last = &mut self.last[slot(tab)];
        if last.as_ref().is_none_or(|(of, _)| *of != at) {
            match load(&self.from, &self.keys, tab, at)? {
                Got::Some(block) => *last = Some((at, block)),
                Got::None => return Ok(Got::None),
                Got::Bad => return Ok(Got::Bad),
            }
        }
        Ok(last
            .as_ref()
            .map_or(Got::None, |(_, block)| Got::Some(block)))
    }

    /// The entry of a file, from its own block or that of its group.
    fn entry(&mut self, tab: &Tab, id: u64) -> io::Result<Got<&[u8]>> {
        let own = At::alone(id);
        let at = if is_there(&self.from, tab, own)? {
            own
        } else {
            At::shared(id)
        };
        Ok(match self.block(tab, at)? {
            Got::Some(block) => match block.get(&member(id)) {
                Some(entry) => Got::Some(entry.as_slice()),
                None => Got::None,
            },
            Got::None => Got::None,
            Got::Bad => Got::Bad,
        })
    }

    pub(crate) fn file(&mut self, id: u64) -> io::Result<Got<FileRecord>> {
        Ok(match self.block(&FILES, At::shared(id))? {
            Got::Some(block) => match block.get(&member(id)) {
                Some(entry) => FileRecord::of_bytes(entry).map_or(Got::Bad, Got::Some),
                None => Got::None,
            },
            Got::None => Got::None,
            Got::Bad => Got::Bad,
        })
    }

    pub(crate) fn text(&mut self, id: u64) -> io::Result<Got<TextRecord>> {
        let kept = match self.entry(&TEXT, id)? {
            Got::Some(entry) => postcard::from_bytes::<Kept>(entry).ok(),
            Got::None => return Ok(Got::None),
            Got::Bad => None,
        };
        let copy = match self.entry(&SEARCH, id)? {
            Got::Some(entry) => std::str::from_utf8(entry).ok(),
            Got::None => Some(""),
            Got::Bad => None,
        };
        let text = kept
            .zip(copy)
            .and_then(|(kept, copy)| packed::unpack(copy, kept));
        Ok(text.map_or(Got::Bad, Got::Some))
    }
}

#[cfg(test)]
#[path = "blocks_tests.rs"]
mod tests;
