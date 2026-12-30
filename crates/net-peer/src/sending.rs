//! A file given to a paired machine, piece by piece.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::time::{SystemTime, UNIX_EPOCH};

use core_protocol::message::MAX_FILE_PIECE;
use sha2::{Digest, Sha256};

/// Why a piece is not given. The copy is over.
#[derive(Debug)]
pub enum NotGiven {
    /// The file is not the one that was opened: its size or its time
    /// changed.
    Changed,
    /// Neither the next piece nor the last one again.
    OutOfOrder,
    Unreadable(io::Error),
}

/// What a file is known by while it is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct State {
    size: u64,
    modified: SystemTime,
}

fn state(file: &File) -> io::Result<State> {
    let meta = file.metadata()?;
    Ok(State {
        size: meta.len(),
        modified: meta.modified()?,
    })
}

/// A piece, and with the last one the SHA-256 of the whole file.
pub type Piece = (Vec<u8>, Option<[u8; 32]>);

/// An open file and how far it was given.
pub struct Sending {
    file: File,
    state: State,
    done: u64,
    sum: Sha256,
    /// Where the last piece began and the sum up to there: it is given
    /// again when it got lost.
    before: (u64, Sha256),
}

impl Sending {
    pub fn begin(file: File) -> io::Result<Self> {
        Ok(Self {
            state: state(&file)?,
            file,
            done: 0,
            sum: Sha256::new(),
            before: (0, Sha256::new()),
        })
    }

    pub fn size(&self) -> u64 {
        self.state.size
    }

    /// When the file was changed last, in seconds since 1970.
    pub fn modified(&self) -> i64 {
        match self.state.modified.duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_secs() as i64,
            Err(before) => -(before.duration().as_secs() as i64),
        }
    }

    fn check(&self) -> Result<(), NotGiven> {
        match state(&self.file) {
            Ok(now) if now == self.state => Ok(()),
            Ok(_) => Err(NotGiven::Changed),
            Err(e) => Err(NotGiven::Unreadable(e)),
        }
    }

    /// The bytes from `offset` on.
    pub fn piece(&mut self, offset: u64) -> Result<Piece, NotGiven> {
        if offset == self.done {
            self.before = (offset, self.sum.clone());
        } else if offset == self.before.0 {
            self.done = offset;
            self.sum = self.before.1.clone();
        } else {
            return Err(NotGiven::OutOfOrder);
        }
        self.check()?;
        let left = self.state.size - offset;
        let mut bytes = vec![0; left.min(MAX_FILE_PIECE as u64) as usize];
        let read = self
            .file
            .seek(SeekFrom::Start(offset))
            .and_then(|_| self.file.read_exact(&mut bytes));
        // Also after it was read: what was read is of the file as it was.
        self.check()?;
        read.map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => NotGiven::Changed,
            _ => NotGiven::Unreadable(e),
        })?;
        self.sum.update(&bytes);
        self.done += bytes.len() as u64;
        let end = (self.done == self.state.size).then(|| self.sum.clone().finalize().into());
        Ok((bytes, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::Duration;

    /// A file of the test's own, and what is in it.
    fn file(name: &str, size: usize) -> (PathBuf, Vec<u8>) {
        let name = format!("centersearch-sending-{}-{name}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let bytes: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        fs::write(&path, &bytes).unwrap();
        (path, bytes)
    }

    fn begin(path: &PathBuf) -> Sending {
        Sending::begin(File::open(path).unwrap()).unwrap()
    }

    #[test]
    fn a_file_is_given_in_pieces_with_its_sum_at_the_end() {
        let (path, bytes) = file("whole", MAX_FILE_PIECE * 2 + 5);
        let mut s = begin(&path);
        assert_eq!(s.size(), bytes.len() as u64);
        let mut got = Vec::new();
        let end = loop {
            let (piece, end) = s.piece(got.len() as u64).unwrap();
            assert!(piece.len() <= MAX_FILE_PIECE);
            got.extend(piece);
            if let Some(end) = end {
                break end;
            }
        };
        assert_eq!(got, bytes);
        assert_eq!(end, <[u8; 32]>::from(Sha256::digest(&bytes)));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_lost_piece_is_given_again_and_counted_once() {
        let (path, bytes) = file("again", MAX_FILE_PIECE + 5);
        let mut s = begin(&path);
        let first = s.piece(0).unwrap();
        assert_eq!(s.piece(0).unwrap(), first);
        let at = MAX_FILE_PIECE as u64;
        let last = s.piece(at).unwrap();
        assert_eq!(s.piece(at).unwrap(), last);
        assert_eq!(last.1.unwrap(), <[u8; 32]>::from(Sha256::digest(&bytes)));
        // Nothing else of the file can be asked for.
        for offset in [0, 1, at + 1] {
            assert!(matches!(s.piece(offset), Err(NotGiven::OutOfOrder)));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_empty_file_is_one_empty_piece() {
        let (path, _) = file("empty", 0);
        let (piece, end) = begin(&path).piece(0).unwrap();
        assert!(piece.is_empty());
        assert_eq!(end.unwrap(), <[u8; 32]>::from(Sha256::digest([])));
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_file_that_changes_on_the_way_is_not_given_further() {
        let (path, bytes) = file("changed", MAX_FILE_PIECE * 2);
        let at = MAX_FILE_PIECE as u64;
        // Longer, shorter, and as long as before.
        for size in [bytes.len() + 1, 10, bytes.len()] {
            fs::write(&path, &bytes).unwrap();
            let mut s = begin(&path);
            s.piece(0).unwrap();
            fs::write(&path, vec![1; size]).unwrap();
            let later = SystemTime::now() + Duration::from_secs(5);
            let again = File::options().write(true).open(&path).unwrap();
            again.set_modified(later).unwrap();
            drop(again);
            assert!(matches!(s.piece(at), Err(NotGiven::Changed)), "{size}");
        }
        fs::remove_file(path).unwrap();
    }
}
