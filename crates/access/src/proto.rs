//! What a user's CenterSearch asks the access service, and the answers.
//!
//! One connection answers one question at a time. A long answer comes in
//! pieces; [`Ask::Stop`] cuts it short, and the service then says
//! [`Answer::Done`] once it holds nothing of the drive any more for it.

use std::fmt;
use std::io;
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Duration;

use core_protocol::message::NetworkAccess;
use core_protocol::{ProtocolError, Validate};
use fs_generic::{Place, Report, Seen, Watching};
use fs_ntfs::{File, JournalNow, Now, Position, Read};
use index_store::NewEntry;
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

/// Raised when the messages change. Both sides must have the same.
pub const VERSION: u32 = 2;

/// Records asked for at once at most.
pub const MOST_RECORDS: usize = 4096;

/// A key or password sealed or opened at most, in bytes.
pub const MOST_SEALED: usize = 64 * 1024;

/// The variables of a plugin at most, in characters.
const MOST_VARIABLES: usize = 32 * 1024;

/// Room for a watch's reports at most, in bytes.
const MOST_BUFFER: usize = 1 << 20;
/// How often a watch may look again at the folders it cannot follow.
const RELIST: RangeInclusive<Duration> = Duration::from_secs(60)..=Duration::from_secs(86_400);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Ask {
    /// First on every connection, answered with [`Answer::Hello`].
    Hello {
        version: u32,
    },
    /// Everything below `dir`: [`Answer::Found`], [`Answer::Entries`] and
    /// [`Answer::Unread`], then [`Answer::Listed`].
    List {
        place: Place,
        dir: PathBuf,
    },
    Look {
        place: Place,
        path: PathBuf,
    },
    Readable {
        dir: PathBuf,
    },
    /// [`Answer::Reports`] until [`Ask::Stop`].
    Watch {
        place: Place,
        how: Watching,
    },
    /// Opens the NTFS drive with the top folder `root` for the questions
    /// below. It stays open as long as the connection.
    Open {
        root: PathBuf,
    },
    Files,
    Number {
        folder: PathBuf,
    },
    Journal,
    Changes {
        at: Position,
    },
    /// [`Answer::Records`], then [`Answer::Done`].
    Records {
        numbers: Vec<u64>,
    },
    /// [`Answer::Pairs`], then [`Answer::Done`].
    Folders,
    /// [`Answer::Table`], then [`Answer::Damaged`].
    Table,
    /// Starts the CenterSearch of the user asking, unless it runs, so that it
    /// goes on after the user signs out (Windows).
    Start,
    /// Starts a plugin in the session the user asking is signed in to:
    /// [`Answer::Process`] or [`Answer::NotSignedIn`] (Windows).
    Plugin(Plugin),
    /// Seals a key for the user asking.
    Seal(Secret),
    /// Opens what was sealed for the user asking.
    Unseal(Vec<u8>),
    /// Ends the answer under way.
    Stop,
}

/// A plugin to start. Its handles are numbers in the program asking.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plugin {
    pub program: PathBuf,
    /// The folder it starts in.
    pub folder: PathBuf,
    /// The security id of the AppContainer it is shut in.
    pub container: String,
    pub network: NetworkAccess,
    /// Its variables as Windows takes them, with the two zeros at the end.
    pub environment: Vec<u16>,
    /// Its input, output and error output.
    pub pipes: [u64; 3],
    /// The job that holds it.
    pub job: u64,
    /// It runs at below-normal priority.
    pub worker: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Answer {
    Hello {
        version: u32,
    },
    /// The user is not on the list.
    NotAllowed,
    Failed(Failure),
    /// Entries found so far.
    Found(u64),
    Entries(Vec<NewEntry>),
    Unread(Vec<PathBuf>),
    Listed {
        skipped: u64,
        unnamed: u64,
        lost: bool,
    },
    Seen(Seen),
    Readable(bool),
    Reports(Vec<Report>),
    Number(u64),
    Journal(JournalNow, bool),
    Changes(Read),
    Records(Vec<Now>),
    Pairs(Vec<(u64, u64)>),
    Table(Vec<File>),
    Damaged(u64),
    Sealed(Vec<u8>),
    Secret(Secret),
    /// The plugin's process, as a handle of the program asking.
    Process(u64),
    /// The user is not signed in to any session.
    NotSignedIn,
    Done,
}

/// Bytes that are wiped when dropped and never printed.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Secret(pub Vec<u8>);

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// An error of the system, with its number when it has one, so the asking
/// side can tell a file that is gone from one that cannot be read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    code: Option<i32>,
    text: String,
}

impl From<io::Error> for Failure {
    fn from(e: io::Error) -> Self {
        Self {
            code: e.raw_os_error(),
            text: e.to_string(),
        }
    }
}

impl From<Failure> for io::Error {
    fn from(f: Failure) -> Self {
        match f.code {
            Some(code) => io::Error::from_raw_os_error(code),
            None => io::Error::other(f.text),
        }
    }
}

impl Validate for Ask {
    const MAX_FRAME: usize = 1 << 20;

    fn validate(&self) -> Result<(), ProtocolError> {
        let too_long = match self {
            Self::Records { numbers } => numbers.len() > MOST_RECORDS,
            Self::Seal(Secret(bytes)) => bytes.len() > MOST_SEALED,
            Self::Unseal(bytes) => bytes.len() > 2 * MOST_SEALED,
            Self::Watch { how, .. } => {
                how.buffer_bytes > MOST_BUFFER || !RELIST.contains(&how.relist_every)
            }
            Self::Plugin(plugin) => {
                if !plugin.environment.ends_with(&[0, 0]) {
                    return Err(ProtocolError::Invalid("variables without an end"));
                }
                plugin.environment.len() > MOST_VARIABLES
            }
            _ => false,
        };
        match too_long {
            true => Err(ProtocolError::Invalid("too much asked for at once")),
            false => Ok(()),
        }
    }
}

impl Validate for Answer {
    fn validate(&self) -> Result<(), ProtocolError> {
        Ok(())
    }
}

/// Room for one piece of a long answer, well below the largest message.
const PIECE: usize = 4 << 20;

/// `items` in pieces that each fit in a message; `size` is about what one
/// takes.
pub fn pieces<T>(items: Vec<T>, size: impl Fn(&T) -> usize) -> impl Iterator<Item = Vec<T>> {
    let mut items = items.into_iter().peekable();
    std::iter::from_fn(move || {
        let (mut piece, mut room) = (Vec::new(), PIECE);
        while let Some(item) = items.next_if(|i| piece.is_empty() || size(i) <= room) {
            room = room.saturating_sub(size(&item));
            piece.push(item);
        }
        (!piece.is_empty()).then_some(piece)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pieces_hold_everything_in_order_and_fit() {
        let items: Vec<usize> = (0..20).map(|i| (i % 4) << 20).collect();
        let cut: Vec<Vec<usize>> = pieces(items.clone(), |&i| i).collect();
        assert!(cut.len() > 1);
        assert!(cut.iter().all(|p| p.iter().sum::<usize>() <= PIECE));
        assert_eq!(cut.concat(), items);
        // One larger than a piece goes alone.
        let large = pieces(vec![1, PIECE + 1, 1], |&i| i);
        assert_eq!(large.map(|p| p.len()).collect::<Vec<_>>(), [1, 1, 1]);
        assert_eq!(pieces(Vec::<u8>::new(), |_| 1).count(), 0);
    }

    #[test]
    fn a_file_that_is_gone_is_told_from_one_that_cannot_be_read() {
        let gone = std::fs::metadata("no such file here").unwrap_err();
        let kind = gone.kind();
        let back = io::Error::from(Failure::from(gone));
        assert_eq!((back.kind(), kind), (kind, io::ErrorKind::NotFound));
    }

    #[test]
    fn a_watch_asks_for_no_more_than_the_service_can_give() {
        let watch = |buffer_bytes, secs| {
            let place = Place {
                root: PathBuf::from("/"),
                excluded: Vec::new(),
                ignored: false,
            };
            let how = Watching {
                buffer_bytes,
                relist_every: Duration::from_secs(secs),
            };
            Ask::Watch { place, how }.validate().is_ok()
        };
        assert!(watch(1 << 20, 300));
        for (bytes, secs) in [(1 << 46, 300), (1 << 16, 0), (1 << 16, u64::MAX)] {
            assert!(!watch(bytes, secs), "{bytes} {secs}");
        }
    }

    #[test]
    fn a_plugins_variables_have_an_end() {
        let ask = |environment: &[u16]| {
            let plugin = Plugin {
                program: PathBuf::new(),
                folder: PathBuf::new(),
                container: String::new(),
                network: NetworkAccess::None,
                environment: environment.to_vec(),
                pipes: [0; 3],
                job: 0,
                worker: true,
            };
            Ask::Plugin(plugin).validate().is_ok()
        };
        assert!(ask(&[65, 61, 0, 0]));
        assert!(!ask(&[]) && !ask(&[65, 61, 0]));
        assert!(!ask(&[0; MOST_VARIABLES + 1]));
    }

    #[test]
    fn a_secret_is_never_printed() {
        let secret = Secret(b"password".to_vec());
        assert_eq!(format!("{:?}", Ask::Seal(secret)), "Seal(Secret)");
    }
}
