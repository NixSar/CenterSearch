//! Searching paired CenterSearch machines on the local network.
//!
//! A [`Node`] is one machine's part: it holds the machine's key pair and
//! its paired machines, listens for them, answers their searches through
//! the [`Answer`] it was given, asks them, and finds machines on the
//! network (mDNS, and a question to the whole network). Every connection is
//! encrypted and both ends prove their keys; a machine whose key is not
//! paired is given no answer. Addresses outside the local network are
//! neither taken nor connected to.

mod ask;
mod call;
mod check;
mod discover;
mod identity;
mod listen;
pub mod listing;
pub mod local;
mod node;
mod pairing;
mod seen;
pub mod sending;
mod store;
mod wire;

use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use core_protocol::message::{MachineState, PeerReply, PeerRequest, ResultRow};

pub use identity::{Key, key_hint};
pub use node::{AskJob, Caller, Node, PairJob};
pub use pairing::plain_code;

/// The port machines listen on unless the settings say otherwise.
pub const DEFAULT_PORT: u16 = 47470;

/// Connections from other machines served at a time, at most.
pub const MAX_CONNECTIONS: usize = 64;

/// A connection silent for this long is closed.
pub const IDLE: Duration = Duration::from_secs(60);

/// A machine that has not answered a search after this long is left out.
pub const ASK_LIMIT: Duration = Duration::from_secs(3);

/// A paired machine seen on the network is checked this often.
pub const CHECK: Duration = Duration::from_secs(60);

/// Answers a paired machine's request; `None` gives no answer and closes
/// the connection.
pub type Answer = Arc<dyn Fn(&Caller<'_>, &PeerRequest) -> Option<PeerReply> + Send + Sync>;

pub struct Config {
    /// This machine's name, as the others see it.
    pub name: String,
    /// Where `peer.key` and `peers.toml` are kept.
    pub folder: PathBuf,
    /// The address listened on: every address of the machine in a
    /// release, loopback in tests.
    pub bind: IpAddr,
    /// The port listened on; 0 takes a free one.
    pub port: u16,
    /// Announce this machine on the network and look for others (mDNS).
    pub announce: bool,
    /// [`IDLE`] in a release.
    pub idle: Duration,
    /// [`CHECK`] in a release; `None` makes no checks, so only an answer
    /// tells that a machine is connected.
    pub check: Option<Duration>,
    /// Machines paired by code, at most; see [`Node::set_most`].
    pub most: u32,
    pub answer: Answer,
}

/// A machine seen on the network or paired.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Machine {
    pub name: String,
    pub paired: bool,
    pub state: MachineState,
    /// "Include in search"; `false` for a machine not paired.
    pub on: bool,
    /// "Allow opening and copying files"; `false` for a machine not paired.
    pub files: bool,
}

/// A pairing code shows for this long.
pub const CODE_TIME: Duration = Duration::from_secs(120);

/// How the last pairing on the machine that showed the code ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairOutcome {
    /// The machine of this name is paired.
    Paired(String),
    /// The other machine did not hold the code.
    NoMatch,
    /// The other machine held the code, but a machine of its name is
    /// paired under another key.
    NameTaken(String),
    /// The other machine held the code, but the most are paired here.
    Full(String),
}

/// The pairing code a machine shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pairing {
    /// The code showing now, 8 digits.
    pub code: Option<String>,
    /// How long it still shows.
    pub seconds_left: u32,
    pub last: Option<PairOutcome>,
}

/// Why pairing with a machine that shows a code did not work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairError {
    /// What was typed is not 8 digits.
    BadCode,
    /// The machine is not seen on the network.
    NotSeen,
    /// No connection to it.
    Unreachable,
    /// It shows another code or none, or the connection broke.
    NoMatch,
    /// A machine of this name is paired already.
    NameTaken,
    /// The most are paired on this machine.
    Full,
    /// The most are paired on the other machine.
    TheyAreFull,
    /// The other machine holds one of this machine's name paired, under
    /// another key.
    TheyHaveOne,
    /// The paired machines could not be saved.
    NotSaved(String),
}

/// One machine's answer to a search.
#[derive(Debug, Clone, PartialEq)]
pub struct Answered {
    pub machine: String,
    /// How many of its entries matched.
    pub total: u64,
    pub rows: Vec<ResultRow>,
    /// Files found by their text are among the matches.
    pub text: bool,
    /// Its files may be copied to this machine.
    pub files: bool,
}

/// Connections from other machines since the node started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counts {
    /// A paired machine's, served.
    pub taken: u64,
    /// Closed unanswered: not a local address, too many at a time, or a
    /// key that is not paired.
    pub refused: u64,
    /// Broken off by an error.
    pub failed: u64,
}
