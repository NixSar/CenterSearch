//! Every message the parts of CenterSearch exchange.
//!
//! - Tray app to service: [`TrayRequest`]. Service to tray app: [`ServiceReply`].
//! - Service to AI worker: [`ServiceToWorker`]. AI worker to service: [`WorkerToService`].
//!
//! New variants go at the end of an enum, never in between: the wire format
//! numbers variants by position.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;
use crate::images::{
    Hardware, IMAGE_EXTENSIONS, ImagesStatus, MAX_PASSWORD, Password, Protection, WorkKind,
    ending_ok,
};
use crate::sounds::MusicFacts;
use crate::validate::{self, Validate};
use crate::videos::VideoFacts;

/// Matches an answer to its request. Chosen by the side that asks.
pub type RequestId = u64;

/// An image's record in media-db.
pub type ImageId = u64;

/// Seconds since 1970-01-01 00:00 UTC.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Timestamp(pub i64);

// Limits, in bytes for text. Anything larger is refused on arrival.

/// The search term typed into the search window.
pub const MAX_QUERY_TEXT: usize = 4 * 1024;
/// One file or folder name. NTFS and ext4 both cap names well below this.
pub const MAX_NAME: usize = 1024;
/// A full folder path.
pub const MAX_PATH: usize = 32 * 1024;
/// Short labels: model names, categories, sources, setting keys, build ids.
pub const MAX_LABEL: usize = 256;
/// Free text meant for people: reasons, descriptions, setting text.
pub const MAX_MESSAGE: usize = 4 * 1024;
/// All text read from one file.
pub const MAX_WORK_TEXT: usize = 10 * 1024 * 1024;
/// Result rows in one request or one answer.
pub const MAX_ROWS: u32 = 1000;
/// Filters in one search.
pub const MAX_FILTERS: usize = 64;
/// Categories in one task or one answer.
pub const MAX_CATEGORIES: usize = 1024;
/// Text boxes in one OCR answer.
pub const MAX_TEXT_BOXES: usize = 4 * 1024;
/// Text of one text box: a line or a word.
pub const MAX_BOX_TEXT: usize = 256;
/// Settings in one settings message, and entries in one list setting.
pub const MAX_SETTINGS: usize = 256;

// Size caps per message type, in packed bytes. Each sits near the largest real
// message of its type, so a hostile sender cannot unpack a few wire bytes into
// many bytes of memory.

/// Tray app to service: the excluded folders of a source.
pub const MAX_TRAY_REQUEST_FRAME: usize = 1024 * 1024;
/// Service to worker: settings or one task with its categories.
pub const MAX_SERVICE_TO_WORKER_FRAME: usize = 1024 * 1024;
/// Worker to service: the text and boxes of one file. The largest valid
/// answer (full text, every box at full text length) fits under it.
pub const MAX_WORKER_TO_SERVICE_FRAME: usize = 12 * 1024 * 1024;

// ---------------------------------------------------------------------------
// Tray app <-> service
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum TrayRequest {
    /// A search, sent on every keystroke.
    Query(Query),
    /// More rows of a search already answered, when the list is scrolled.
    MoreRows { query: RequestId, rows: RowRange },
    /// Stop working on a search. Sent when a newer keystroke replaces it.
    Cancel { query: RequestId },
    /// The sources and the service's own details, for the window and the
    /// settings page. Answered with [`ServiceReply::Status`].
    Status { id: RequestId },
    /// Scan a source again from scratch.
    Rescan { id: RequestId, volume: u32 },
    /// Forget an unplugged source and everything indexed on it.
    Forget { id: RequestId, volume: u32 },
    /// Keep an offline drive: its forget time starts again from now.
    KeepDrive { id: RequestId, volume: u32 },
    /// Days an unplugged drive is kept; `None` keeps it for good.
    SetForgetAfter {
        id: RequestId,
        volume: u32,
        days: Option<u32>,
    },
    /// "Excluded folders" of a source: all of them, each below its top
    /// folder or as a full path.
    SetExcluded {
        id: RequestId,
        volume: u32,
        folders: Vec<String>,
    },
    /// "Exclude from plugins" of a source: every plugin that does not index
    /// it.
    SetWithoutPlugins {
        id: RequestId,
        volume: u32,
        plugins: Vec<String>,
    },
    /// Index a whole drive, given by its top folder (`E:\`, or a mount
    /// point on Linux). It becomes a source.
    AddDrive { id: RequestId, root: String },
    /// Index one folder and everything below it. It becomes a source.
    AddFolder { id: RequestId, path: String },
    /// Stop indexing a source and drop everything indexed from it.
    RemoveSource { id: RequestId, volume: u32 },
    /// The two switches of Settings > Indexing. Also records that the
    /// first-start question was answered.
    SetIndexing {
        id: RequestId,
        /// "Index all hard drives and SSDs".
        fixed_drives: bool,
        /// "Also index hard drives and SSDs I connect later".
        add_new_fixed_drives: bool,
    },
    /// Turns the ignore list of a whole drive on or off.
    SetIgnoreList {
        id: RequestId,
        volume: u32,
        on: bool,
    },
    /// Stop the service. Carried out only by a service started by hand
    /// (`centersearch-service run`); the installed service refuses it.
    StopService { id: RequestId },
    /// Index a network folder and everything below it: a share path
    /// (`\\server\share\folder`; on Windows the tray app turns a mapped
    /// drive letter into it), on Linux also a path at or below a network
    /// mount. Opened first; it becomes a source, belonging to the user who
    /// asks, once that worked. `sign_in`: the share's account (Linux; on
    /// Windows the system keeps it).
    AddNetworkFolder {
        id: RequestId,
        path: String,
        sign_in: Option<ShareSignIn>,
    },
    /// "Sign in…" at a network source: opens it again, on Linux with this
    /// account.
    SignInToNetworkFolder {
        id: RequestId,
        volume: u32,
        sign_in: Option<ShareSignIn>,
    },
    /// How often a network source is scanned again, in minutes
    /// ([`RESCAN_MINUTES`]).
    SetRescanMinutes {
        id: RequestId,
        volume: u32,
        minutes: u32,
    },
    /// Enable or disable a plugin.
    SetPluginOn {
        id: RequestId,
        plugin: String,
        on: bool,
    },
    /// One of a plugin's settings, checked against its `plugin.toml`.
    SetPluginSetting {
        id: RequestId,
        plugin: String,
        setting: Setting,
    },
    /// Settings > Network > "Share search with paired computers".
    SetPeersOn { id: RequestId, on: bool },
    /// Forget a paired machine: it is no longer asked or answered.
    Unpair { id: RequestId, machine: String },
    /// Settings > Network > "Unlock text search…": sends the password, the
    /// key file or both of a paired machine to it.
    SendTextKey {
        id: RequestId,
        machine: String,
        password: crate::images::Password,
        /// The key file's full path on this computer; empty: none.
        key_file: String,
    },
    /// "Include in search" of one paired machine.
    SetMachineOn {
        id: RequestId,
        machine: String,
        on: bool,
    },
    /// "Show pairing code": a new code shows on this machine for two
    /// minutes.
    ShowPairingCode { id: RequestId },
    /// "Pair…": pair with the machine that shows the code.
    PairWith {
        id: RequestId,
        machine: String,
        code: String,
    },
    /// "Try failed and skipped again".
    RetryWork { id: RequestId },
    /// "Delete everything read from images".
    DeleteImageData { id: RequestId },
    /// Choose or change what protects the key. `password` and `key_file`
    /// belong to the new kind; `old_password` opens a locked store.
    SetImageProtection {
        id: RequestId,
        kind: Protection,
        password: Password,
        key_file: String,
        old_password: Password,
    },
    /// "Unlock…".
    UnlockImages { id: RequestId, password: Password },
    /// "Lock now".
    LockImages { id: RequestId },
    /// "Ask for the password every time the service starts". Turned off, the
    /// password comes with it, to be kept.
    SetAskPassword {
        id: RequestId,
        ask: bool,
        password: Password,
    },
    /// Preview pane: what a file of this computer was found by. Answered with
    /// [`ServiceReply::PreviewText`].
    PreviewText {
        id: RequestId,
        path: String,
        search: SearchText,
    },
    /// Reads a scanned page of a PDF again, for the places of what was
    /// looked for. Answered with [`ServiceReply::PreviewMarks`].
    PreviewPage {
        id: RequestId,
        /// The paired machine that has the file; empty: this computer.
        machine: String,
        path: String,
        page: u32,
        search: SearchText,
    },
    /// A paired machine's file, drawn there. Answered with
    /// [`ServiceReply::Preview`].
    PreviewFrom {
        id: RequestId,
        machine: String,
        view: PreviewView,
    },
    /// The preview asked for last is no longer wanted.
    StopPreview { id: RequestId },
    /// The text of a paired machine's file, or the stored text of a
    /// document. Answered with [`ServiceReply::Text`].
    ReadText {
        id: RequestId,
        /// The paired machine that has the file; empty: this computer, for
        /// its documents only.
        machine: String,
        path: String,
        /// Counted from 0; `None`: the whole text. Of one over
        /// [`MAX_WHOLE_TEXT`] the first part with a match, or the first of
        /// all.
        part: Option<u32>,
        /// Set when the file was found by its text.
        search: Option<SearchText>,
    },
    /// Settings > Network > "Maximum paired computers" ([`PEERS_MOST`])
    /// and "Maximum results per computer" ([`PEER_ROWS`]).
    SetPeerLimits {
        id: RequestId,
        machines: u32,
        rows: u32,
    },
    /// The first rows of a search from the paired machines, with an id and
    /// an order of its own. Answered with one [`Results`] for each machine
    /// that answers ([`Source::Peer`]) and [`ServiceReply::AllDone`]. A
    /// newer one takes its place.
    AskPeers(Query),
    /// Settings > Network > a paired computer's "Allow opening and copying files".
    SetMachineFiles {
        id: RequestId,
        machine: String,
        on: bool,
    },
    /// Asks a paired machine about a copy of one of its files, as
    /// [`PeerRequest::File`]. Answered with [`ServiceReply::File`]; nothing
    /// else is answered on the connection until then.
    File {
        id: RequestId,
        machine: String,
        copy: u64,
        ask: FileAsk,
    },
}

/// What was typed in the search box, with the saved searches it uses.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct SearchText {
    pub text: String,
    pub shortcuts: Vec<Shortcut>,
}

/// One page or picture of a file, as it is asked for.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PreviewView {
    pub path: String,
    /// The page, counted from 0; `None`: the first with a match, or the
    /// first of all.
    pub page: Option<u32>,
    /// The room there is for it, in pixels.
    pub width: u32,
    pub height: u32,
    /// Set when the file was found by its text.
    pub search: Option<SearchText>,
}

/// The longest side of a preview asked of another computer, in pixels.
pub const MAX_PREVIEW_SIDE: u32 = 8192;
/// A preview's JPEG, at most.
pub const MAX_PREVIEW_BYTES: usize = 6 * 1024 * 1024;
/// A text file shown as a whole, at most; larger ones come in parts.
pub const MAX_WHOLE_TEXT: usize = 5 * 1024 * 1024;
/// One part of a larger one, at most.
pub const MAX_TEXT_PART: usize = 256 * 1024;
/// Marks on one page, at most.
pub const MAX_MARKS: usize = 4096;
/// Pages or parts named in one list, at most.
pub const MAX_PREVIEW_PAGES: usize = 4096;
/// Pieces of text looked for in one file, at most.
pub const MAX_MARK_TERMS: usize = 256;

/// A place on a page, in shares of its width and height.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Mark {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// A piece of text looked for, as it is compared.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct MarkTerm {
    pub text: String,
    /// Capital and small letters are told apart.
    pub case: bool,
    /// Accents count.
    pub accents: bool,
}

/// What a file was found by; only the pieces when its text is not known,
/// and nothing while the stored text is locked.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct FoundBy {
    pub terms: Vec<MarkTerm>,
    /// An image: the lines with a match.
    pub marks: Vec<Mark>,
    /// A PDF: the parts of its stored text with a match, counted from 0;
    /// a blank row is between two parts.
    pub parts: Vec<u32>,
    /// How many parts that text has.
    pub of: u32,
}

/// A paired machine's drawing of a file.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct PreviewPicture {
    /// Why there is none, for the user; empty when there is one.
    pub problem: String,
    /// The PDF's pages; 0 for an image.
    pub pages: u32,
    pub page: u32,
    /// A JPEG; of a video, the picture from 10% into it; of music, its
    /// cover, and empty without one.
    pub picture: Vec<u8>,
    pub video: Option<VideoFacts>,
    pub music: Option<Box<MusicFacts>>,
    pub marks: Vec<Mark>,
    /// The pages with a match, in order. Only with the first page asked for.
    pub found: Vec<u32>,
    /// Scanned pages that may hold a match, in order.
    pub scans: Vec<u32>,
}

/// The text of a file, lines ended by `\n`.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum FileText {
    /// Why there is none, for the user.
    Problem(String),
    /// The file holds something else than text.
    NotText,
    Whole(String),
    /// One of a larger file's parts, counted from 0.
    Part {
        part: u32,
        parts: u32,
        text: String,
    },
}

/// The places on a page read again, or why it was not read.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct PageMarks {
    pub problem: String,
    pub marks: Vec<Mark>,
}

/// A pairing code as typed, at most: 8 digits, a dash and spaces.
pub const MAX_PAIRING_CODE: usize = 32;

/// A pairing code as shown: `1234-5678`.
pub fn pairing_code_text(code: &str) -> String {
    match (code.get(..4), code.get(4..)) {
        (Some(a), Some(b)) if !b.is_empty() => format!("{a}-{b}"),
        _ => code.to_owned(),
    }
}

/// The rescan intervals a network source may have, in minutes.
pub const RESCAN_MINUTES: std::ops::RangeInclusive<u32> = 5..=1440;

/// Saved searches one search may use, the ones inside them counted.
pub const MAX_SHORTCUTS: usize = 64;
/// One shortcut name, in characters; see [`shortcut_name_problem`].
pub const MAX_SHORTCUT_NAME: usize = 32;
/// The saved text of all the saved searches one search uses, together.
pub const MAX_SHORTCUT_TEXT: usize = 16 * 1024;

/// A saved search the search text uses by its shortcut (`name:`), with its
/// saved text.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub name: String,
    pub text: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Query {
    pub id: RequestId,
    pub text: String,
    pub filters: Vec<Filter>,
    /// Every saved search the text uses, and those they use in turn. The
    /// service stores none: they come with each search.
    pub shortcuts: Vec<Shortcut>,
    pub sort: Sort,
    /// Only the rows on screen are asked for.
    pub rows: RowRange,
    /// Entries of offline drives and network folders are found too
    /// (Settings > Search > "Show files on disconnected drives").
    pub include_offline: bool,
}

/// Rows `start` up to, not including, `end`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct RowRange {
    pub start: u32,
    pub end: u32,
}

impl RowRange {
    pub fn len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Filter {
    /// File extension without the dot, for example `pdf`.
    Extension(String),
    Source(SourceKind),
    Category(String),
    ModifiedFrom(Timestamp),
    ModifiedUntil(Timestamp),
    SizeAtLeast(u64),
    SizeAtMost(u64),
    /// Leave out hidden and system files and folders.
    NoHidden,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Relevance,
    Name,
    Folder,
    Size,
    Modified,
    Created,
    /// The part of the name after the last dot.
    Extension,
    /// Folder, hidden and system flags.
    Attributes,
}

/// Kind of source, for filtering.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceKind {
    Local,
    Network,
    Peer,
    Plugin,
}

/// Where a part of the results came from, shown next to them.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Local,
    /// A network folder or SMB share, by its label.
    Network {
        share: String,
    },
    /// Another CenterSearch machine, by its name.
    Peer {
        machine: String,
    },
    /// A search-source plugin, by its name.
    Plugin {
        name: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[expect(
    clippy::large_enum_variant,
    reason = "a status is sent once a second and lives for one frame; a box would only add an allocation"
)]
pub enum ServiceReply {
    /// Rows of a search from one source. Slower sources send theirs later
    /// under the same query id.
    Results(Results),
    /// One source has nothing more for this search.
    SourceDone {
        query: RequestId,
        source: Source,
    },
    /// Every source has finished this search.
    AllDone {
        query: RequestId,
    },
    /// Something the tray app shows the user.
    Notice(Notice),
    /// The search term could not be read: the word, and why.
    QueryError {
        query: RequestId,
        word: String,
        message: String,
    },
    Status(Status),
    /// A request without other answer was carried out.
    Done {
        id: RequestId,
    },
    /// A request was not carried out, with the message for the user.
    Refused {
        id: RequestId,
        message: String,
    },
    /// A network folder wants a username and password, or others than it
    /// got; `message` says what was wrong, empty when none was given.
    SignInNeeded {
        id: RequestId,
        message: String,
    },
    PreviewText {
        id: RequestId,
        found: FoundBy,
    },
    PreviewMarks {
        id: RequestId,
        page: PageMarks,
    },
    Preview {
        id: RequestId,
        preview: PreviewPicture,
    },
    Text {
        id: RequestId,
        text: FileText,
    },
    File {
        id: RequestId,
        reply: FileReply,
    },
}

/// The room on the drive that holds the index and the text plugins read.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Space {
    pub free: u64,
    /// What the next save of the index and the text still to be read take.
    pub needed: u64,
}

/// The service's details and its sources.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Status {
    pub id: RequestId,
    pub version: String,
    pub index_folder: String,
    pub settings_folder: String,
    /// Installed with administrator rights: the access service reads the
    /// names of all files.
    pub administrator_rights: bool,
    /// Empty when the log goes to standard error.
    pub logs_folder: String,
    /// Every source: each drive and folder the user chose to index.
    pub sources: Vec<SourceStatus>,
    /// "Index all hard drives and SSDs".
    pub fixed_drives: bool,
    /// "Also index hard drives and SSDs I connect later".
    pub add_new_fixed_drives: bool,
    /// The first-start question ("Index all hard drives and SSDs now?") was
    /// answered, so the window does not ask it again.
    pub first_start_answered: bool,
    /// Every plugin in the plugins folder.
    pub plugins: Vec<PluginStatus>,
    /// Settings > Network.
    pub peers: PeersStatus,
    /// What plugins keep and the work on files.
    pub images: ImagesStatus,
    /// The size of the index file on disk; 0 until it is first saved.
    pub index_bytes: u64,
    /// The room on the drive the index is on; `None` while not known.
    pub space: Option<Space>,
    /// The service can keep a share's password (Linux, with a key store).
    pub keeps_sign_in: bool,
}

/// Other CenterSearch machines on the local network, for Settings >
/// Network.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PeersStatus {
    /// "Share search with paired computers".
    pub on: bool,
    /// "Maximum paired computers" ([`PEERS_MOST`]).
    pub most: u32,
    /// "Maximum results per computer" ([`PEER_ROWS`]).
    pub rows: u32,
    /// Why sharing is on and could not be started; empty while it runs.
    pub problem: String,
    /// This machine's name, as the others see it; empty while off.
    pub name: String,
    /// Every machine seen on the network or paired.
    pub machines: Vec<MachineStatus>,
    /// The pairing code showing on this machine, 8 digits; empty when
    /// none shows.
    pub code: String,
    /// Seconds the code still shows.
    pub code_seconds: u32,
    /// How the last pairing with a code this machine showed ended.
    pub last_pairing: LastPairing,
}

impl Default for PeersStatus {
    fn default() -> Self {
        Self {
            on: false,
            most: PEERS_MOST_DEFAULT,
            rows: PEER_ROWS_DEFAULT,
            problem: String::new(),
            name: String::new(),
            machines: Vec::new(),
            code: String::new(),
            code_seconds: 0,
            last_pairing: LastPairing::None,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub enum LastPairing {
    /// No code was tried since the last one was shown.
    #[default]
    None,
    /// The machine of this name is paired.
    Paired { machine: String },
    /// "The code did not match."
    NoMatch,
    /// The code matched, but a machine of this name is paired already.
    NameTaken { machine: String },
    /// The code matched, but as many machines as the setting allows are
    /// paired.
    Full { machine: String },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct MachineStatus {
    pub name: String,
    pub paired: bool,
    pub state: MachineState,
    /// "Include in search"; `false` for a machine not paired.
    pub on: bool,
    /// The machine took this computer's password or key file for what
    /// its plugins keep: its answers hold files found by their text.
    pub text: bool,
    /// "Allow opening and copying files": the machine may read files of this one.
    pub files: bool,
}

/// Whether a machine can be asked, and if not, why. A machine not paired is
/// `Connected` while it is seen on the network, or `OtherVersion`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineState {
    /// Not seen on the network, or not reached yet.
    Offline,
    /// Reached, and it holds this machine paired.
    Connected,
    /// It says itself that it does not hold this machine paired.
    Unpaired,
    /// Seen on the network and not reached.
    NotAnswering,
    /// Only a machine of its name with another key is seen.
    PairAgain,
    /// It speaks another version of the peer protocol.
    OtherVersion,
}

/// Machines listed in one status answer, at most.
pub const MAX_MACHINES: usize = 256;

// ---------------------------------------------------------------------------
// Machine <-> machine (net-peer)
// ---------------------------------------------------------------------------

/// The version of the messages two machines exchange. Sent before
/// anything else; a machine of another version is not answered.
pub const PEER_PROTOCOL_VERSION: u8 = 11;
/// Rows one machine gives for one search, at most.
pub const MAX_PEER_ROWS: u32 = 1000;
/// Settings > Network > "Maximum paired computers".
pub const PEERS_MOST: std::ops::RangeInclusive<u32> = 1..=32;
pub const PEERS_MOST_DEFAULT: u32 = 10;
/// Settings > Network > "Maximum results per computer".
pub const PEER_ROWS: std::ops::RangeInclusive<u32> = 10..=MAX_PEER_ROWS;
pub const PEER_ROWS_DEFAULT: u32 = 50;
/// A machine's search: the text with its saved searches and filters.
pub const MAX_PEER_REQUEST_FRAME: usize = 64 * 1024;
/// A machine's answer: rows whose names and folders do not fit under it
/// are left out.
pub const MAX_PEER_REPLY_FRAME: usize = 8 * 1024 * 1024;

/// What a machine asks a paired machine.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum PeerRequest {
    /// The first rows of a search, as the search window's own
    /// ([`Query`]). Answered with [`PeerReply::Rows`].
    Search {
        id: RequestId,
        /// How many rows are wanted, [`MAX_PEER_ROWS`] at most.
        rows: u32,
        text: String,
        filters: Vec<Filter>,
        shortcuts: Vec<Shortcut>,
        sort: Sort,
    },
    /// The password, the key file or both that open what the asked
    /// machine's plugins keep. Answered with [`PeerReply::TextKey`]; once
    /// they open it, that machine's answers hold files found by their
    /// text.
    TextKey {
        id: RequestId,
        password: crate::images::Password,
        key_file: Option<KeyFileHash>,
    },
    /// Draws a file of the asked machine's index. A machine has one preview
    /// at a time: this ends the one before. Answered with
    /// [`PeerReply::Preview`].
    Preview { id: RequestId, view: PreviewView },
    /// Reads a scanned page again. Answered with [`PeerReply::Marks`].
    PreviewPage {
        id: RequestId,
        path: String,
        page: u32,
        search: SearchText,
    },
    /// Ends the preview being made. Answered with [`PeerReply::Stopped`].
    StopPreview { id: RequestId },
    /// Reads a text file, as [`TrayRequest::ReadText`]. Answered with
    /// [`PeerReply::Text`].
    ReadText {
        id: RequestId,
        path: String,
        part: Option<u32>,
        search: Option<SearchText>,
    },
    /// Reads a file for a copy, or lists a folder. Answered with
    /// [`PeerReply::File`].
    File {
        id: RequestId,
        copy: u64,
        ask: FileAsk,
    },
}

/// Below the service's data folder: the files opened from paired machines.
/// The window puts them there, the service empties it when it starts.
pub const OPENED_FOLDER: &str = "opened";

/// Bytes of a file sent at a time, at most.
pub const MAX_FILE_PIECE: usize = 1024 * 1024;

/// What is asked about a copy of a paired machine's file. `copy`, beside
/// it, is a number the asking machine makes for each copy.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum FileAsk {
    /// Answered with [`FileReply::Opened`].
    Open { path: String },
    /// The bytes from `offset` on: the end of the piece before, or once
    /// more its start. Answered with [`FileReply::Piece`].
    Piece { offset: u64 },
    /// Answered with [`FileReply::Closed`].
    Close,
    /// What is in a folder, in the order of the names, from the one after
    /// `after` on; empty: from the first. Answered with
    /// [`FileReply::Listed`].
    List { path: String, after: String },
}

/// Files and folders in one [`FileReply::Listed`], at most.
pub const MAX_LISTED: usize = 1000;

/// A file or folder in a folder of a paired machine.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: Timestamp,
    pub created: Option<Timestamp>,
}

/// Why a machine does not give a file. The window writes the text.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileRefusal {
    /// "Allow opening and copying files" is off there.
    NotAllowed,
    /// It is gone, its drive is not connected, or it may not be read.
    NotAvailable,
    /// It is stored only in the cloud.
    OnlineOnly,
    /// A program has it for itself.
    Locked,
    /// The copy was silent for too long, or the file changed.
    Interrupted,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum FileReply {
    Opened {
        size: u64,
        modified: Timestamp,
    },
    /// At most [`MAX_FILE_PIECE`] bytes; with the last ones the SHA-256 of
    /// the whole file.
    Piece {
        bytes: Vec<u8>,
        end: Option<[u8; 32]>,
    },
    Closed,
    /// The copy is over.
    Refused(FileRefusal),
    /// From the own service only: the machine did not answer. It may be
    /// asked again.
    NoAnswer,
    /// At most [`MAX_LISTED`]; `more`: further ones follow the last.
    Listed {
        entries: Vec<FileEntry>,
        more: bool,
    },
    /// As many files as the machine gives at a time are being copied. The
    /// file is asked for again until it is its turn.
    Wait,
}

/// What a key file gives to a key: its hash, 64 bytes. Not shown when a
/// message is printed, and overwritten with zeros when it is dropped.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq)]
pub struct KeyFileHash(pub Vec<u8>);

impl zeroize::Zeroize for KeyFileHash {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl Drop for KeyFileHash {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(self);
    }
}

impl std::fmt::Debug for KeyFileHash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("KeyFileHash(…)")
    }
}

/// What a paired machine answers.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum PeerReply {
    /// At most [`MAX_PEER_ROWS`] rows, and how many matched in all. No row
    /// opens anything ([`RowOpen::Nothing`]).
    Rows {
        id: RequestId,
        total: u64,
        rows: Vec<ResultRow>,
        /// Files found by their text are among the matches: the asking
        /// machine gave the password or key file.
        text: bool,
        /// "Allow opening and copying files" is on for the asking machine.
        files: bool,
    },
    /// Whether what [`PeerRequest::TextKey`] carried opens what this
    /// machine's plugins keep.
    TextKey {
        id: RequestId,
        opens: bool,
    },
    Preview {
        id: RequestId,
        preview: PreviewPicture,
    },
    Marks {
        id: RequestId,
        page: PageMarks,
    },
    Stopped {
        id: RequestId,
    },
    Text {
        id: RequestId,
        text: FileText,
    },
    File {
        id: RequestId,
        reply: FileReply,
    },
}

/// One plugin, for Settings > Plugins.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PluginStatus {
    /// Its plugin file's name without the ending, in small letters: how
    /// requests name it.
    pub folder: String,
    /// Its plugin file's name.
    pub file: String,
    pub name: String,
    pub version: String,
    pub kind: PluginKind,
    pub description: String,
    pub network: NetworkAccess,
    /// The system holds the plugin to its declared network access.
    pub network_enforced: bool,
    /// Enabled: its program runs. A plugin that cannot run is disabled.
    pub on: bool,
    pub state: PluginState,
    /// Why the app disabled it; empty when the user did, or it is enabled.
    pub reason: String,
    /// What it is doing, in words; empty while disabled.
    pub activity: String,
    /// Its settings with their values now.
    pub settings: Vec<PluginSetting>,
}

/// The excluded folders of one source, at most.
pub const MAX_EXCLUDED: usize = 256;

fn excluded(folders: &[String]) -> Result<(), ProtocolError> {
    validate::count(folders, MAX_EXCLUDED, "too many folders")?;
    let mut folders = folders.iter();
    folders.try_for_each(|f| validate::non_empty_text(f, MAX_PATH, "folder"))
}

fn without_plugins(plugins: &[String]) -> Result<(), ProtocolError> {
    validate::count(plugins, MAX_PLUGINS, "too many plugins")?;
    let mut plugins = plugins.iter();
    plugins.try_for_each(|p| validate::non_empty_text(p, MAX_LABEL, "plugin"))
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginKind {
    /// Answers searches.
    Search,
    /// Does work on files (the AI workers).
    Worker,
}

/// The network access a plugin declares in its `plugin.toml`.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetworkAccess {
    None,
    /// The local network, not the internet.
    Local,
    Internet,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    /// Off by the user.
    Off,
    Starting,
    Running,
    /// Waiting to be started again after it stopped.
    Restarting,
    /// Turned off by the service, with the reason.
    TurnedOff {
        reason: String,
    },
    /// Cannot be started here, with the reason.
    CannotStart {
        reason: String,
    },
}

/// One setting a plugin offers, with its value now.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct PluginSetting {
    pub key: String,
    pub label: String,
    pub kind: SettingKind,
    pub value: SettingValue,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum SettingKind {
    Bool,
    Int { min: i64, max: i64 },
    Text,
    Choice { choices: Vec<String> },
}

impl SettingKind {
    /// Whether `value` is a value of this kind.
    pub fn allows(&self, value: &SettingValue) -> bool {
        match (self, value) {
            (Self::Bool, SettingValue::Bool(_)) => true,
            (Self::Int { min, max }, SettingValue::Int(v)) => (*min..=*max).contains(v),
            (Self::Text, SettingValue::Text(t)) => t.len() <= MAX_MESSAGE,
            (Self::Choice { choices }, SettingValue::Text(t)) => choices.contains(t),
            _ => false,
        }
    }
}

/// One source: a whole drive, or one folder and everything below it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct SourceStatus {
    /// The source's section of the index.
    pub volume: u32,
    pub label: String,
    /// Where it is now, or was last: the drive's top folder or the folder.
    pub root: String,
    /// The file system, such as `NTFS` or `exFAT`; empty if not known.
    pub kind: String,
    pub state: SourceState,
    /// Entries in the index from this source.
    pub entries: u64,
    pub memory_bytes: u64,
    /// Folders the last scan could not read.
    pub skipped: u64,
    /// (Linux) Folders past the system's watch limits: listed again every
    /// 5 minutes instead of followed live.
    pub unwatched: u64,
    /// `None`: kept for good.
    pub forget_after_days: Option<u32>,
    /// `true`: one folder; `false`: a whole drive.
    pub folder: bool,
    /// Added by a fixed-drive switch, not by hand.
    pub by_switch: bool,
    /// Whether its ignore list is on. `None`: it has none, as a folder and
    /// a drive that no place on the list can be on.
    pub ignore_list: Option<bool>,
    /// Entries the scan running now has found so far; 0 when no scan runs.
    pub found: u64,
    /// A network folder (then `folder` is `true` too).
    pub network: bool,
    /// The user a network source belongs to; empty for other sources.
    pub owner: String,
    /// How often a network source is scanned again, in minutes; 0 when it
    /// is not scanned on a schedule (followed by change reports).
    pub rescan_minutes: u32,
    /// A network source not reached because its owner is not signed in
    /// (Windows): it waits for them.
    pub waiting_for_owner: bool,
    /// A network source not reached because the share wants a username and
    /// password.
    pub sign_in_needed: bool,
    /// The sources (by volume) it takes the place of once it is read; until
    /// then its entries are not found by searches.
    pub replaces: Vec<u32>,
    /// Its top folder on this computer. Differs from `root` for a share the
    /// service connects itself (Linux).
    pub folders_top: String,
    /// Its excluded folders, below its top folder.
    pub excluded: Vec<String>,
    /// The plugins that do not index it ([`PluginStatus::folder`]).
    pub without_plugins: Vec<String>,
}

/// A share's account, on its way from the tray app to the service (Linux).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct ShareSignIn {
    /// `name`, `DOMAIN\name` or `name@domain`.
    pub user: String,
    pub password: Password,
    /// Keep it for the next start of the service.
    pub remember: bool,
}

impl Validate for ShareSignIn {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.user, MAX_LABEL, "username")?;
        validate::text(&self.password.0, MAX_PASSWORD, "password")
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceState {
    Online,
    Updating,
    Offline { last_seen: Timestamp },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Results {
    pub query: RequestId,
    pub source: Source,
    /// Matches from this source, of which only `rows` are sent.
    pub total: u64,
    /// Position of the first row in `rows`.
    pub first_row: u32,
    /// Files of this search were found by the text read from them: rows
    /// have room for a matching line.
    pub lines: bool,
    /// Files are still being looked up by their text: one more answer from
    /// the first row on follows, with those files in it.
    pub text_comes: bool,
    pub rows: Vec<ResultRow>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct ResultRow {
    pub name: String,
    pub folder: String,
    pub size: u64,
    pub modified: Timestamp,
    pub created: Timestamp,
    pub is_dir: bool,
    pub hidden: bool,
    pub system: bool,
    /// The name or the folder was longer than this message carries
    /// ([`MAX_NAME`], [`MAX_PATH`]) and was cut short, so the row does not
    /// give the real path and cannot be opened from it.
    pub cut: bool,
    /// The row's drive or network folder is not connected: the row is
    /// shown only with the offline tick, and actions that need the file
    /// leave it out.
    pub offline: bool,
    /// What opening the row does. Rows of the index: [`RowOpen::Path`] is
    /// not sent, the window opens `folder` and `name`; plugin rows say it.
    pub open: RowOpen,
    /// The file was found by the text read from it: the line of that text
    /// that matches.
    pub line: Option<MatchLine>,
}

/// The longest matching line a row carries, in bytes.
pub const MAX_MATCH_LINE: usize = 600;
/// The most matched parts marked in one line.
pub const MAX_MATCH_PARTS: usize = 32;

/// A line of a file's text with the matched parts marked.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct MatchLine {
    pub text: String,
    /// The matched parts as byte ranges of `text`, in order, apart, each
    /// on character boundaries.
    pub bold: Vec<(u32, u32)>,
}

impl Validate for MatchLine {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.text, MAX_MATCH_LINE, "matching line")?;
        validate::count(&self.bold, MAX_MATCH_PARTS, "too many matched parts")?;
        let mut from = 0;
        for &(start, end) in &self.bold {
            let (start, end) = (start as usize, end as usize);
            if start < from
                || end <= start
                || !self.text.is_char_boundary(start)
                || !self.text.is_char_boundary(end)
            {
                return Err(ProtocolError::Invalid("matched part"));
            }
            from = end;
        }
        Ok(())
    }
}

/// What opening a result row does.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub enum RowOpen {
    /// The row's own folder and name (rows of the index), or nothing.
    #[default]
    Own,
    /// Nothing can be opened.
    Nothing,
    /// A file or folder.
    Path(String),
    /// An `http` or `https` link, opened in the default browser after the
    /// user's click.
    Link(String),
    /// A file of a paired machine, which lets it be copied here. Set by the
    /// own service: no machine and no plugin says it.
    Copy,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Notice {
    /// A worker is consistently slow. It keeps running.
    WorkerSlow {
        worker: String,
        now_per_min: f32,
        normal_per_min: Option<f32>,
    },
    /// A slow worker is back to normal speed.
    WorkerRecovered { worker: String },
    /// A worker was stopped for good, with the reason.
    WorkerDisabled { worker: String, reason: String },
    /// A part refused at connection, with the message for the user.
    PartRefused { part: String, message: String },
    /// An unplugged drive will be forgotten in `days` days unless kept.
    DriveForgetSoon {
        volume: u32,
        label: String,
        days: u32,
    },
}

// ---------------------------------------------------------------------------
// Service <-> AI worker
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum ServiceToWorker {
    /// "Are you alive?" Answered with [`WorkerToService::Pong`].
    Ping {
        id: RequestId,
    },
    /// The worker's settings. Answered with [`WorkerToService::SettingsApplied`].
    Settings {
        id: RequestId,
        values: Vec<Setting>,
    },
    Task(WorkerTask),
    /// Stop working on a task or a search. Answered with
    /// [`WorkerToService::TaskFailed`] once the worker is free, unless the
    /// result was on its way.
    CancelTask {
        id: RequestId,
    },
    /// Finish up and exit.
    Shutdown,
    /// A search for a search plugin: the text typed, and how many rows at
    /// most ([`MAX_PLUGIN_ROWS`]). Answered with
    /// [`WorkerToService::SearchRows`] until one has `done`.
    Search {
        id: RequestId,
        text: String,
        rows: u32,
    },
    /// Load the model for one kind of work, from a file in the models
    /// folder. Answered with [`WorkerToService::ModelLoaded`] or
    /// [`WorkerToService::ModelRefused`].
    LoadModel {
        id: RequestId,
        task: WorkKind,
        path: String,
    },
}

/// Rows a search plugin gives for one search, at most.
pub const MAX_PLUGIN_ROWS: u32 = 100;

/// One row of a search plugin's answer.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct PluginRow {
    /// Shown as the row's name ([`MAX_NAME`]).
    pub title: String,
    /// Shown as the row's second line or folder column ([`MAX_MESSAGE`]).
    pub detail: String,
    pub open: RowOpen,
}

/// The worker reads the image from the open file the service hands it:
/// `file` is that file's number in the worker (a handle on Windows; on
/// Linux the file comes over the worker's file socket, and `file` counts
/// them). `extension` is the file's, in lower case. The image's path is
/// never sent, and neither are pixels.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum WorkerTask {
    Ocr {
        id: RequestId,
        image: ImageId,
        file: u64,
        extension: String,
    },
    Tag {
        id: RequestId,
        image: ImageId,
        file: u64,
        extension: String,
        categories: Vec<String>,
    },
    /// A document's own text.
    Text {
        id: RequestId,
        image: ImageId,
        file: u64,
        extension: String,
    },
}

impl WorkerTask {
    pub fn id(&self) -> RequestId {
        match self {
            Self::Ocr { id, .. } | Self::Tag { id, .. } | Self::Text { id, .. } => *id,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum WorkerToService {
    Pong {
        id: RequestId,
    },
    SettingsApplied {
        id: RequestId,
    },
    /// The text of an image or a document.
    TextRead(TextRead),
    Tagged(Tagged),
    TaskFailed {
        id: RequestId,
        reason: String,
    },
    /// Rows for a search; `done` on the last part.
    SearchRows {
        id: RequestId,
        rows: Vec<PluginRow>,
        done: bool,
    },
    ModelLoaded {
        id: RequestId,
    },
    /// The model was not loaded, with the reason for the user.
    ModelRefused {
        id: RequestId,
        reason: String,
    },
    /// What the worker runs on, sent after it took its settings and again
    /// when that changes.
    Hardware(Hardware),
    /// The worker itself can go no further, as after a fault of the
    /// GPU: the image waits, and the worker is started again.
    /// The reason goes after "because".
    GivenBack {
        id: RequestId,
        reason: String,
    },
    /// A step within the work under way, such as a page read: the worker
    /// goes forward, however long the whole takes.
    Progress,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TextRead {
    pub task: RequestId,
    pub image: ImageId,
    pub model: String,
    pub text: String,
    /// The file has more text than this.
    pub cut: bool,
    /// The lines of a picture and where they are.
    pub boxes: Vec<TextBox>,
}

/// Where a piece of text sits in the image. Position and size are shares of
/// the image's width and height, 0 to 1.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TextBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub text: String,
    pub confidence: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Tagged {
    pub task: RequestId,
    pub image: ImageId,
    pub model: String,
    pub categories: Vec<CategoryScore>,
    pub description: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct CategoryScore {
    pub category: String,
    /// 0 to 1.
    pub score: f32,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct Setting {
    pub key: String,
    pub value: SettingValue,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum SettingValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    List(Vec<String>),
}

// ---------------------------------------------------------------------------
// Checks on arrival
// ---------------------------------------------------------------------------

fn row_range(r: &RowRange) -> Result<(), ProtocolError> {
    if r.end < r.start {
        return Err(ProtocolError::Invalid("row range ends before it starts"));
    }
    if r.len() > MAX_ROWS {
        return Err(ProtocolError::Invalid("too many rows asked for"));
    }
    Ok(())
}

fn source(s: &Source) -> Result<(), ProtocolError> {
    match s {
        Source::Local => Ok(()),
        Source::Network { share } => validate::non_empty_text(share, MAX_LABEL, "share label"),
        Source::Peer { machine } => validate::non_empty_text(machine, MAX_LABEL, "machine name"),
        Source::Plugin { name } => validate::non_empty_text(name, MAX_LABEL, "plugin name"),
    }
}

impl Validate for TrayRequest {
    const MAX_FRAME: usize = MAX_TRAY_REQUEST_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Query(q) | Self::AskPeers(q) => q.validate(),
            Self::MoreRows { rows, .. } => row_range(rows),
            Self::Cancel { .. }
            | Self::Status { .. }
            | Self::Rescan { .. }
            | Self::Forget { .. }
            | Self::KeepDrive { .. }
            | Self::SetForgetAfter { .. }
            | Self::RemoveSource { .. }
            | Self::SetIndexing { .. }
            | Self::SetIgnoreList { .. }
            | Self::SetPeersOn { .. }
            | Self::ShowPairingCode { .. }
            | Self::RetryWork { .. }
            | Self::DeleteImageData { .. }
            | Self::LockImages { .. }
            | Self::StopPreview { .. }
            | Self::StopService { .. } => Ok(()),
            Self::PreviewText { path, search, .. } => {
                validate::non_empty_text(path, MAX_PATH, "file")?;
                search.validate()
            }
            Self::PreviewPage {
                machine,
                path,
                search,
                ..
            } => {
                validate::text(machine, MAX_LABEL, "machine name")?;
                validate::non_empty_text(path, MAX_PATH, "file")?;
                search.validate()
            }
            Self::ReadText {
                machine,
                path,
                search,
                ..
            } => {
                validate::text(machine, MAX_LABEL, "machine name")?;
                validate::non_empty_text(path, MAX_PATH, "file")?;
                search.iter().try_for_each(Validate::validate)
            }
            Self::PreviewFrom { machine, view, .. } => {
                validate::non_empty_text(machine, MAX_LABEL, "machine name")?;
                view.validate()
            }
            Self::SendTextKey {
                machine,
                password,
                key_file,
                ..
            } => {
                validate::non_empty_text(machine, MAX_LABEL, "machine")?;
                validate::text(&password.0, crate::images::MAX_PASSWORD, "password")?;
                validate::text(key_file, MAX_PATH, "key file")?;
                if password.0.is_empty() && key_file.is_empty() {
                    return Err(ProtocolError::Invalid("neither a password nor a key file"));
                }
                Ok(())
            }
            Self::UnlockImages { password, .. } => {
                validate::non_empty_text(&password.0, MAX_PASSWORD, "password")
            }
            Self::SetAskPassword { ask, password, .. } => {
                validate::text(&password.0, MAX_PASSWORD, "password")?;
                if *ask != password.0.is_empty() {
                    return Err(ProtocolError::Invalid("password"));
                }
                Ok(())
            }
            Self::SetImageProtection {
                kind,
                password,
                key_file,
                old_password,
                ..
            } => {
                validate::text(&password.0, MAX_PASSWORD, "password")?;
                validate::text(&old_password.0, MAX_PASSWORD, "password")?;
                validate::text(key_file, MAX_PATH, "key file")?;
                // Each kind comes with what it needs and nothing else.
                if *kind == Protection::None
                    || kind.has_password() == password.0.is_empty()
                    || kind.has_key_file() == key_file.is_empty()
                {
                    return Err(ProtocolError::Invalid("protection"));
                }
                Ok(())
            }
            Self::PairWith { machine, code, .. } => {
                validate::non_empty_text(machine, MAX_LABEL, "machine name")?;
                validate::non_empty_text(code, MAX_PAIRING_CODE, "pairing code")
            }
            Self::Unpair { machine, .. }
            | Self::SetMachineOn { machine, .. }
            | Self::SetMachineFiles { machine, .. } => {
                validate::non_empty_text(machine, MAX_LABEL, "machine name")
            }
            Self::File { machine, ask, .. } => {
                validate::non_empty_text(machine, MAX_LABEL, "machine name")?;
                ask.validate()
            }
            Self::SetPeerLimits { machines, rows, .. } => {
                if PEERS_MOST.contains(machines) && PEER_ROWS.contains(rows) {
                    Ok(())
                } else {
                    Err(ProtocolError::Invalid("limits of paired machines"))
                }
            }
            Self::SetExcluded { folders, .. } => excluded(folders),
            Self::SetWithoutPlugins { plugins, .. } => without_plugins(plugins),
            Self::AddDrive { root, .. } => validate::non_empty_text(root, MAX_PATH, "drive"),
            Self::AddFolder { path, .. } => validate::non_empty_text(path, MAX_PATH, "folder"),
            Self::AddNetworkFolder { path, sign_in, .. } => {
                validate::non_empty_text(path, MAX_PATH, "folder")?;
                sign_in.as_ref().map_or(Ok(()), Validate::validate)
            }
            Self::SignInToNetworkFolder { sign_in, .. } => {
                sign_in.as_ref().map_or(Ok(()), Validate::validate)
            }
            Self::SetRescanMinutes { minutes, .. } => {
                if RESCAN_MINUTES.contains(minutes) {
                    Ok(())
                } else {
                    Err(ProtocolError::Invalid("rescan interval"))
                }
            }
            Self::SetPluginOn { plugin, .. } => {
                validate::non_empty_text(plugin, MAX_LABEL, "plugin")
            }
            Self::SetPluginSetting {
                plugin, setting, ..
            } => {
                validate::non_empty_text(plugin, MAX_LABEL, "plugin")?;
                setting.validate()
            }
        }
    }
}

impl Validate for Query {
    fn validate(&self) -> Result<(), ProtocolError> {
        search_parts(&self.text, &self.filters, &self.shortcuts)?;
        row_range(&self.rows)
    }
}

impl Validate for PeerRequest {
    const MAX_FRAME: usize = MAX_PEER_REQUEST_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Search {
                rows,
                text,
                filters,
                shortcuts,
                ..
            } => {
                if !(1..=MAX_PEER_ROWS).contains(rows) {
                    return Err(ProtocolError::Invalid("number of rows"));
                }
                search_parts(text, filters, shortcuts)
            }
            Self::TextKey {
                password, key_file, ..
            } => {
                validate::text(&password.0, crate::images::MAX_PASSWORD, "password")?;
                match key_file {
                    Some(hash) if hash.0.len() != 64 => {
                        Err(ProtocolError::Invalid("key file hash"))
                    }
                    None if password.0.is_empty() => {
                        Err(ProtocolError::Invalid("neither a password nor a key file"))
                    }
                    _ => Ok(()),
                }
            }
            Self::Preview { view, .. } => view.validate(),
            Self::PreviewPage { path, search, .. } => {
                validate::non_empty_text(path, MAX_PATH, "file")?;
                search.validate()
            }
            Self::StopPreview { .. } => Ok(()),
            Self::ReadText { path, search, .. } => {
                validate::non_empty_text(path, MAX_PATH, "file")?;
                search.iter().try_for_each(Validate::validate)
            }
            Self::File { ask, .. } => ask.validate(),
        }
    }
}

impl Validate for SearchText {
    fn validate(&self) -> Result<(), ProtocolError> {
        search_parts(&self.text, &[], &self.shortcuts)
    }
}

impl Validate for PreviewView {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.path, MAX_PATH, "file")?;
        let sides = 1..=MAX_PREVIEW_SIDE;
        if !sides.contains(&self.width) || !sides.contains(&self.height) {
            return Err(ProtocolError::Invalid("preview size"));
        }
        self.search.iter().try_for_each(Validate::validate)
    }
}

fn marks(marks: &[Mark]) -> Result<(), ProtocolError> {
    validate::count(marks, MAX_MARKS, "too many marks")?;
    let share = |v: f32| (0.0..=1.0).contains(&v);
    if marks
        .iter()
        .all(|m| share(m.x) && share(m.y) && share(m.width) && share(m.height))
    {
        Ok(())
    } else {
        Err(ProtocolError::Invalid("mark"))
    }
}

impl Validate for FoundBy {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::count(&self.terms, MAX_MARK_TERMS, "too many pieces of text")?;
        for term in &self.terms {
            validate::non_empty_text(&term.text, MAX_SHORTCUT_TEXT, "piece of text")?;
        }
        validate::count(&self.parts, MAX_PREVIEW_PAGES, "too many parts")?;
        marks(&self.marks)
    }
}

impl Validate for PageMarks {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::text(&self.problem, MAX_MESSAGE, "reason")?;
        marks(&self.marks)
    }
}

impl Validate for FileText {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Problem(why) => validate::non_empty_text(why, MAX_MESSAGE, "reason"),
            Self::NotText => Ok(()),
            Self::Whole(text) => validate::text(text, MAX_WHOLE_TEXT, "file's text"),
            Self::Part { part, parts, text } => {
                if part >= parts {
                    return Err(ProtocolError::Invalid("part"));
                }
                validate::text(text, MAX_TEXT_PART, "part of a file's text")
            }
        }
    }
}

impl Validate for PreviewPicture {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::text(&self.problem, MAX_MESSAGE, "reason")?;
        validate::count(&self.picture, MAX_PREVIEW_BYTES, "preview too large")?;
        let shown = !self.picture.is_empty() || self.music.is_some();
        if self.problem.is_empty() != shown {
            return Err(ProtocolError::Invalid("preview"));
        }
        self.video.iter().try_for_each(VideoFacts::check)?;
        self.music.iter().try_for_each(|music| music.check())?;
        for list in [&self.found, &self.scans] {
            validate::count(list, MAX_PREVIEW_PAGES, "too many pages")?;
            if list.iter().any(|page| *page >= self.pages) {
                return Err(ProtocolError::Invalid("page"));
            }
        }
        if self.page >= self.pages.max(1) {
            return Err(ProtocolError::Invalid("page"));
        }
        marks(&self.marks)
    }
}

impl Validate for PeerReply {
    const MAX_FRAME: usize = MAX_PEER_REPLY_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Rows { total, rows, .. } => {
                validate::count(rows, MAX_PEER_ROWS as usize, "too many rows in one answer")?;
                if rows.len() as u64 > *total {
                    return Err(ProtocolError::Invalid("rows beyond the total"));
                }
                for row in rows {
                    validate::non_empty_text(&row.name, MAX_NAME, "file name")?;
                    validate::text(&row.folder, MAX_PATH, "folder path")?;
                    row.line.iter().try_for_each(Validate::validate)?;
                    if row.open != RowOpen::Nothing {
                        return Err(ProtocolError::Invalid("a machine's row opens something"));
                    }
                }
                Ok(())
            }
            Self::TextKey { .. } | Self::Stopped { .. } => Ok(()),
            Self::Preview { preview, .. } => preview.validate(),
            Self::Text { text, .. } => text.validate(),
            Self::Marks { page, .. } => page.validate(),
            Self::File { reply, .. } => match reply {
                FileReply::NoAnswer => Err(ProtocolError::Invalid("an answer that is none")),
                reply => reply.validate(),
            },
        }
    }
}

impl Validate for FileAsk {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Open { path } => validate::non_empty_text(path, MAX_PATH, "file"),
            Self::Piece { .. } | Self::Close => Ok(()),
            Self::List { path, after } => {
                validate::non_empty_text(path, MAX_PATH, "folder")?;
                validate::text(after, MAX_NAME, "file name")
            }
        }
    }
}

impl Validate for FileReply {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Opened { .. } | Self::Closed | Self::Refused(_) | Self::NoAnswer | Self::Wait => {
                Ok(())
            }
            Self::Piece { bytes, .. } => {
                validate::count(bytes, MAX_FILE_PIECE, "a piece of a file is too large")
            }
            Self::Listed { entries, .. } => {
                validate::count(entries, MAX_LISTED, "too many files in one answer")?;
                for entry in entries {
                    let name = entry.name.as_str();
                    validate::non_empty_text(name, MAX_NAME, "file name")?;
                    if matches!(name, "." | "..") || name.contains(['/', '\0']) {
                        return Err(ProtocolError::Invalid("file name"));
                    }
                }
                Ok(())
            }
        }
    }
}

/// Why `name` cannot be a shortcut name, in words for the user; `None`
/// when it can. Any alphabet will do; what the search syntax uses will
/// not.
pub fn shortcut_name_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("A keyword can't be empty.".into());
    }
    if name.starts_with('!') {
        return Some("A keyword can't start with an exclamation mark.".into());
    }
    for c in name.chars() {
        if matches!(c, ':' | '|' | '"') {
            return Some(format!("The character {c} is not allowed in a keyword."));
        }
        if c.is_whitespace() {
            return Some("A keyword can't contain a space.".into());
        }
        if c.is_control() || invisible(c) {
            return Some("A keyword can't contain invisible characters.".into());
        }
    }
    (name.chars().count() > MAX_SHORTCUT_NAME)
        .then(|| format!("A keyword can have at most {MAX_SHORTCUT_NAME} characters."))
}

/// Characters that show nothing or turn the direction of the text around
/// them: two names could look the same.
fn invisible(c: char) -> bool {
    matches!(c,
        '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}'
        | '\u{180b}'..='\u{180f}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
        | '\u{2060}'..='\u{206f}' | '\u{3164}' | '\u{feff}' | '\u{ffa0}'
        | '\u{fff0}'..='\u{fffb}' | '\u{e0000}'..='\u{e0fff}')
}

/// The parts every search has, the window's and a machine's.
fn search_parts(
    text: &str,
    filters: &[Filter],
    shortcuts: &[Shortcut],
) -> Result<(), ProtocolError> {
    {
        validate::text(text, MAX_QUERY_TEXT, "search term too long")?;
        validate::count(filters, MAX_FILTERS, "too many filters")?;
        for f in filters {
            match f {
                Filter::Extension(e) => validate::non_empty_text(e, MAX_LABEL, "extension")?,
                Filter::Category(c) => validate::non_empty_text(c, MAX_LABEL, "category")?,
                Filter::Source(_)
                | Filter::ModifiedFrom(_)
                | Filter::ModifiedUntil(_)
                | Filter::SizeAtLeast(_)
                | Filter::SizeAtMost(_)
                | Filter::NoHidden => {}
            }
        }
        validate::count(shortcuts, MAX_SHORTCUTS, "too many saved searches")?;
        let mut saved = 0usize;
        for s in shortcuts {
            if shortcut_name_problem(&s.name).is_some() {
                return Err(ProtocolError::Invalid("shortcut name"));
            }
            saved += s.text.len();
        }
        if saved > MAX_SHORTCUT_TEXT {
            return Err(ProtocolError::Invalid("saved searches too long"));
        }
        Ok(())
    }
}

impl Validate for ServiceReply {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Results(r) => r.validate(),
            Self::SourceDone { source: s, .. } => source(s),
            Self::AllDone { .. } | Self::Done { .. } => Ok(()),
            Self::PreviewText { found, .. } => found.validate(),
            Self::PreviewMarks { page, .. } => page.validate(),
            Self::Preview { preview, .. } => preview.validate(),
            Self::Text { text, .. } => text.validate(),
            Self::File { reply, .. } => reply.validate(),
            Self::Notice(n) => n.validate(),
            Self::QueryError { word, message, .. } => {
                validate::text(word, MAX_QUERY_TEXT, "word")?;
                validate::text(message, MAX_MESSAGE, "message")
            }
            Self::Status(s) => s.validate(),
            Self::Refused { message, .. } | Self::SignInNeeded { message, .. } => {
                validate::text(message, MAX_MESSAGE, "message")
            }
        }
    }
}

/// Sources listed in one status answer, at most.
pub const MAX_SOURCES: usize = 1024;

impl Validate for Status {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.version, MAX_LABEL, "version")?;
        validate::text(&self.index_folder, MAX_PATH, "index folder")?;
        validate::text(&self.settings_folder, MAX_PATH, "settings folder")?;
        validate::text(&self.logs_folder, MAX_PATH, "logs folder")?;
        validate::count(&self.sources, MAX_SOURCES, "too many sources")?;
        for d in &self.sources {
            validate::text(&d.label, MAX_LABEL, "source label")?;
            validate::text(&d.root, MAX_PATH, "source folder")?;
            validate::text(&d.kind, MAX_LABEL, "file system")?;
            validate::text(&d.owner, MAX_LABEL, "source owner")?;
            validate::count(&d.replaces, MAX_SOURCES, "too many sources")?;
            validate::text(&d.folders_top, MAX_PATH, "source folder")?;
            excluded(&d.excluded)?;
            without_plugins(&d.without_plugins)?;
        }
        validate::count(&self.plugins, MAX_PLUGINS, "too many plugins")?;
        self.plugins.iter().try_for_each(Validate::validate)?;
        validate::text(&self.peers.problem, MAX_MESSAGE, "reason")?;
        validate::text(&self.peers.name, MAX_LABEL, "machine name")?;
        validate::text(&self.peers.code, 8, "pairing code")?;
        if let LastPairing::Paired { machine }
        | LastPairing::NameTaken { machine }
        | LastPairing::Full { machine } = &self.peers.last_pairing
        {
            validate::non_empty_text(machine, MAX_LABEL, "machine name")?;
        }
        validate::count(&self.peers.machines, MAX_MACHINES, "too many machines")?;
        self.peers
            .machines
            .iter()
            .try_for_each(|m| validate::non_empty_text(&m.name, MAX_LABEL, "machine name"))?;
        self.images.validate()
    }
}

/// Plugins listed in one status answer, at most.
pub const MAX_PLUGINS: usize = 256;

impl Validate for PluginStatus {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.folder, MAX_LABEL, "plugin folder")?;
        validate::non_empty_text(&self.name, MAX_LABEL, "plugin name")?;
        validate::text(&self.version, MAX_LABEL, "plugin version")?;
        validate::text(&self.description, MAX_MESSAGE, "plugin description")?;
        validate::text(&self.file, MAX_LABEL, "plugin file")?;
        validate::text(&self.reason, MAX_MESSAGE, "reason")?;
        validate::text(&self.activity, MAX_MESSAGE, "activity")?;
        match &self.state {
            PluginState::TurnedOff { reason } | PluginState::CannotStart { reason } => {
                validate::text(reason, MAX_MESSAGE, "reason")?
            }
            PluginState::Off
            | PluginState::Starting
            | PluginState::Running
            | PluginState::Restarting => {}
        }
        validate::count(&self.settings, MAX_SETTINGS, "too many settings")?;
        self.settings.iter().try_for_each(Validate::validate)
    }
}

impl Validate for PluginSetting {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.key, MAX_LABEL, "setting key")?;
        validate::non_empty_text(&self.label, MAX_LABEL, "setting label")?;
        if let SettingKind::Choice { choices } = &self.kind {
            validate::count(choices, MAX_SETTINGS, "too many choices")?;
            choices
                .iter()
                .try_for_each(|c| validate::non_empty_text(c, MAX_LABEL, "choice"))?;
        }
        if !self.kind.allows(&self.value) {
            return Err(ProtocolError::Invalid("setting value"));
        }
        Ok(())
    }
}

impl Validate for Results {
    fn validate(&self) -> Result<(), ProtocolError> {
        source(&self.source)?;
        validate::count(&self.rows, MAX_ROWS as usize, "too many rows in one answer")?;
        if self.first_row as u64 + self.rows.len() as u64 > self.total {
            return Err(ProtocolError::Invalid("rows beyond the total"));
        }
        for row in &self.rows {
            validate::non_empty_text(&row.name, MAX_NAME, "file name")?;
            validate::text(&row.folder, MAX_PATH, "folder path")?;
            row_open(&row.open)?;
            row.line.iter().try_for_each(Validate::validate)?;
        }
        Ok(())
    }
}

impl Validate for Notice {
    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::WorkerSlow {
                worker,
                now_per_min,
                normal_per_min,
            } => {
                validate::non_empty_text(worker, MAX_LABEL, "worker name")?;
                speed(*now_per_min)?;
                if let Some(n) = normal_per_min {
                    speed(*n)?;
                }
                Ok(())
            }
            Self::WorkerRecovered { worker } => {
                validate::non_empty_text(worker, MAX_LABEL, "worker name")
            }
            Self::WorkerDisabled { worker, reason } => {
                validate::non_empty_text(worker, MAX_LABEL, "worker name")?;
                validate::text(reason, MAX_MESSAGE, "reason")
            }
            Self::PartRefused { part, message } => {
                validate::non_empty_text(part, MAX_LABEL, "part name")?;
                validate::text(message, MAX_MESSAGE, "message")
            }
            Self::DriveForgetSoon { label, .. } => validate::text(label, MAX_LABEL, "drive label"),
        }
    }
}

fn speed(per_min: f32) -> Result<(), ProtocolError> {
    if !per_min.is_finite() || per_min < 0.0 {
        return Err(ProtocolError::Invalid("speed"));
    }
    Ok(())
}

impl Validate for ServiceToWorker {
    const MAX_FRAME: usize = MAX_SERVICE_TO_WORKER_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Ping { .. } | Self::CancelTask { .. } | Self::Shutdown => Ok(()),
            Self::Settings { values, .. } => {
                validate::count(values, MAX_SETTINGS, "too many settings")?;
                values.iter().try_for_each(Validate::validate)
            }
            Self::Task(t) => t.validate(),
            Self::Search { text, rows, .. } => {
                validate::text(text, MAX_QUERY_TEXT, "search term too long")?;
                if *rows == 0 || *rows > MAX_PLUGIN_ROWS {
                    return Err(ProtocolError::Invalid("plugin rows asked for"));
                }
                Ok(())
            }
            Self::LoadModel { path, .. } => validate::non_empty_text(path, MAX_PATH, "model file"),
        }
    }
}

/// A plugin row's path: a full path on a local drive of this system, so
/// that opening it cannot reach a URL handler, another computer or a
/// program found by name. Windows: a drive letter, `:\` and no other `:`.
/// Linux: starting with `/`. No control characters, no `.` or `..` parts.
pub fn local_path_ok(p: &str) -> bool {
    if p.chars().any(char::is_control) || p.split(['\\', '/']).any(|c| c == "." || c == "..") {
        return false;
    }
    if cfg!(windows) {
        let b = p.as_bytes();
        b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && b[2] == b'\\'
            && !p[2..].contains(':')
    } else {
        p.starts_with('/')
    }
}

fn row_open(open: &RowOpen) -> Result<(), ProtocolError> {
    match open {
        RowOpen::Own | RowOpen::Nothing | RowOpen::Copy => Ok(()),
        RowOpen::Path(p) => {
            validate::non_empty_text(p, MAX_PATH, "row path")?;
            if local_path_ok(p) {
                Ok(())
            } else {
                Err(ProtocolError::Invalid("row path"))
            }
        }
        RowOpen::Link(l) => {
            validate::text(l, MAX_MESSAGE, "row link")?;
            let lower = l.to_ascii_lowercase();
            let rest = lower
                .strip_prefix("https://")
                .or_else(|| lower.strip_prefix("http://"));
            match rest {
                Some(r) if !r.is_empty() && !l.chars().any(|c| c.is_control() || c == ' ') => {
                    Ok(())
                }
                _ => Err(ProtocolError::Invalid("row link")),
            }
        }
    }
}

impl Validate for PluginRow {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.title, MAX_NAME, "row title")?;
        validate::text(&self.detail, MAX_MESSAGE, "row detail")?;
        if matches!(self.open, RowOpen::Own | RowOpen::Copy) {
            return Err(ProtocolError::Invalid("plugin row without what it opens"));
        }
        row_open(&self.open)
    }
}

impl Validate for WorkerTask {
    fn validate(&self) -> Result<(), ProtocolError> {
        let known = match self {
            Self::Ocr { extension, .. } | Self::Tag { extension, .. } => {
                IMAGE_EXTENSIONS.contains(&extension.as_str())
            }
            Self::Text { extension, .. } => ending_ok(extension),
        };
        if !known {
            return Err(ProtocolError::Invalid("file extension"));
        }
        match self {
            Self::Ocr { .. } | Self::Text { .. } => Ok(()),
            Self::Tag { categories, .. } => {
                validate::count(categories, MAX_CATEGORIES, "too many categories")?;
                categories
                    .iter()
                    .try_for_each(|c| validate::non_empty_text(c, MAX_LABEL, "category"))
            }
        }
    }
}

impl Validate for Setting {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.key, MAX_LABEL, "setting key")?;
        match &self.value {
            SettingValue::Bool(_) | SettingValue::Int(_) => Ok(()),
            SettingValue::Float(x) if x.is_finite() => Ok(()),
            SettingValue::Float(_) => Err(ProtocolError::Invalid("setting number")),
            SettingValue::Text(t) => validate::text(t, MAX_MESSAGE, "setting text"),
            SettingValue::List(items) => {
                validate::count(items, MAX_SETTINGS, "setting list too long")?;
                items
                    .iter()
                    .try_for_each(|i| validate::text(i, MAX_MESSAGE, "setting list entry"))
            }
        }
    }
}

impl Validate for WorkerToService {
    const MAX_FRAME: usize = MAX_WORKER_TO_SERVICE_FRAME;

    fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Pong { .. }
            | Self::SettingsApplied { .. }
            | Self::ModelLoaded { .. }
            | Self::Progress => Ok(()),
            Self::TextRead(o) => o.validate(),
            Self::Tagged(t) => t.validate(),
            Self::Hardware(h) => h.validate(),
            Self::TaskFailed { reason, .. }
            | Self::ModelRefused { reason, .. }
            | Self::GivenBack { reason, .. } => validate::text(reason, MAX_MESSAGE, "reason"),
            Self::SearchRows { rows, .. } => {
                validate::count(rows, MAX_PLUGIN_ROWS as usize, "too many plugin rows")?;
                rows.iter().try_for_each(Validate::validate)
            }
        }
    }
}

impl Validate for TextRead {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.model, MAX_LABEL, "model name")?;
        validate::text(&self.text, MAX_WORK_TEXT, "text too long")?;
        validate::count(&self.boxes, MAX_TEXT_BOXES, "too many text boxes")?;
        for b in &self.boxes {
            validate::unit(b.x, "text box position")?;
            validate::unit(b.y, "text box position")?;
            validate::unit(b.width, "text box size")?;
            validate::unit(b.height, "text box size")?;
            if b.x + b.width > 1.0 + f32::EPSILON || b.y + b.height > 1.0 + f32::EPSILON {
                return Err(ProtocolError::Invalid("text box outside the image"));
            }
            validate::unit(b.confidence, "text box confidence")?;
            validate::text(&b.text, MAX_BOX_TEXT, "text box text")?;
        }
        Ok(())
    }
}

impl Validate for Tagged {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.model, MAX_LABEL, "model name")?;
        validate::count(&self.categories, MAX_CATEGORIES, "too many categories")?;
        for c in &self.categories {
            validate::non_empty_text(&c.category, MAX_LABEL, "category")?;
            validate::unit(c.score, "category score")?;
        }
        if let Some(d) = &self.description {
            validate::text(d, MAX_MESSAGE, "description")?;
        }
        Ok(())
    }
}
