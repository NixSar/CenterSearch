//! Changing what is on a share, for programs that save there.

use std::io;

use super::conn::{ECHO, FLUSH, HEADER, QUERY_INFO, SET_INFO, WRITE, odd};
use super::share::{FileId, Found, Share, fine};
use super::wire::{Bytes, Out, utf16};

/// What to do about a file that is there, or is not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Make {
    /// Open the one that is there.
    Open = 1,
    /// Make a new one; it is an error when there is one.
    New = 2,
    /// Open it, or make it.
    Either = 3,
    /// Empty the one that is there.
    Empty = 4,
    /// Make it, or empty the one that is there.
    Fresh = 5,
}

/// Reading, writing, and looking at it.
const WRITING: u32 = 0x12_019f;
const DELETING: u32 = 0x11_0080;
const ATTRIBUTES: u32 = 0x10_0180;
const A_FILE: u32 = 0x40;
const A_FOLDER: u32 = 1;
/// A link itself, not what it leads to.
const ITSELF: u32 = 0x20_0000;

/// The kinds of details of a file that are asked for or set.
const BASIC: u8 = 4;
const RENAME: u8 = 10;
const DELETE: u8 = 13;
const LENGTH: u8 = 20;
const TAG: u8 = 35;
/// Of the disk behind the share.
const SPACE: u8 = 7;

/// The room on a share, in units of `unit` bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Space {
    pub total: u64,
    pub free: u64,
    pub unit: u32,
}

impl Share {
    pub fn open_to_write(&mut self, path: &str, make: Make) -> io::Result<(FileId, Found)> {
        self.create(path, WRITING, make as u32, A_FILE)
    }

    pub fn make_folder(&mut self, path: &str) -> io::Result<Found> {
        let (file, found) = self.create(path, 0x10_0081, Make::New as u32, A_FOLDER)?;
        self.close(&file)?;
        Ok(found)
    }

    /// Writes at most [`super::share::PIECE`] bytes; how many were taken.
    pub fn write(&mut self, file: &FileId, at: u64, data: &[u8]) -> io::Result<u32> {
        let body = Out::default()
            .u16(49)
            .u16(HEADER as u16 + 48)
            .u32(data.len() as u32)
            .u64(at)
            .bytes(file)
            .bytes(&[0; 16])
            .bytes(data)
            .0;
        let reply = fine(self.conn.ask(WRITE, &body)?)?;
        let taken = reply.u32(68).ok_or_else(odd)?;
        if taken as usize > data.len() {
            return Err(odd());
        }
        Ok(taken)
    }

    /// Has the server write the file to its disk.
    pub fn flush(&mut self, file: &FileId) -> io::Result<()> {
        let body = Out::default().u16(24).u16(0).u32(0).bytes(file).0;
        fine(self.conn.ask(FLUSH, &body)?).map(drop)
    }

    pub fn set_length(&mut self, file: &FileId, len: u64) -> io::Result<()> {
        self.set(file, LENGTH, &len.to_le_bytes())
    }

    /// Sets when it was read and written; `None` leaves a time as it is.
    pub fn set_times(
        &mut self,
        path: &str,
        read: Option<u64>,
        written: Option<u64>,
    ) -> io::Result<()> {
        let times = Out::default()
            .u64(0)
            .u64(read.unwrap_or(0))
            .u64(written.unwrap_or(0))
            .u64(0)
            .u64(0)
            .0;
        self.change(path, ATTRIBUTES, 0, BASIC, &times)
    }

    /// Deletes a file, a link, or an empty folder.
    pub fn delete(&mut self, path: &str, folder: bool) -> io::Result<()> {
        let kind = if folder { A_FOLDER } else { A_FILE };
        self.change(path, DELETING, kind | ITSELF, DELETE, &[1])
    }

    /// Renames or moves within the share; `replace`: over a file that is
    /// there.
    pub fn rename(&mut self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        let name = utf16(to);
        let new = Out::default()
            .bytes(&[replace.into(), 0, 0, 0, 0, 0, 0, 0])
            .u64(0)
            .u32(name.len() as u32)
            .bytes(&name)
            .0;
        self.change(from, DELETING, ITSELF, RENAME, &new)
    }

    fn set(&mut self, file: &FileId, kind: u8, to: &[u8]) -> io::Result<()> {
        let body = Out::default()
            .u16(33)
            .bytes(&[1, kind])
            .u32(to.len() as u32)
            .u16(HEADER as u16 + 32)
            .u16(0)
            .u32(0)
            .bytes(file)
            .bytes(to)
            .0;
        fine(self.conn.ask(SET_INFO, &body)?).map(drop)
    }

    /// Details of a file (`about` 1) or of the disk it is on (2).
    fn details(&mut self, file: &FileId, about: u8, kind: u8, len: u32) -> io::Result<Vec<u8>> {
        let body = Out::default()
            .u16(41)
            .bytes(&[about, kind])
            .u32(len)
            .u16(0)
            .u16(0)
            .u32(0)
            .u32(0)
            .u32(0)
            .bytes(file)
            .0;
        let reply = fine(self.conn.ask(QUERY_INFO, &body)?)?;
        let at = reply.u16(66).ok_or_else(odd)?;
        reply
            .part(at.into(), len as usize)
            .map(<[u8]>::to_vec)
            .ok_or_else(odd)
    }

    /// What kind of link or stand-in an open file is; 0 for none.
    pub fn tag(&mut self, file: &FileId) -> io::Result<u32> {
        self.details(file, 1, TAG, 8)?.u32(4).ok_or_else(odd)
    }

    /// The room on the disk that holds `path`.
    pub fn space(&mut self, path: &str) -> io::Result<Space> {
        let (file, _) = self.open(path, None)?;
        let told = self.details(&file, 2, SPACE, 32);
        if !self.is_dead() {
            self.close(&file)?;
        }
        let told = told?;
        let read = || {
            Some(Space {
                total: told.u64(0)?,
                // What this user may still fill.
                free: told.u64(8)?,
                unit: told.u32(24)?.checked_mul(told.u32(28)?)?,
            })
        };
        read().ok_or_else(odd)
    }

    /// Whether the server still answers.
    pub fn answers(&mut self) -> bool {
        let body = Out::default().u16(4).u16(0).0;
        self.conn.ask(ECHO, &body).is_ok()
    }

    /// Opens `path`, sets one kind of details, and closes it.
    fn change(
        &mut self,
        path: &str,
        access: u32,
        options: u32,
        kind: u8,
        to: &[u8],
    ) -> io::Result<()> {
        let (file, _) = self.create(path, access, Make::Open as u32, options)?;
        let done = self.set(&file, kind, to);
        if !self.is_dead() {
            self.close(&file)?;
        }
        done
    }
}
