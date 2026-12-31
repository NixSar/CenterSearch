//! The messages between the kernel and a FUSE file system: what is asked,
//! and the answers' forms.

use super::change::Space;
use super::nodes::{Nodes, inside};
use super::share::{EPOCH, FOLDER, Found, PIECE};
use super::wire::{Bytes, Out};

/// The largest question: a write of [`PIECE`] and its headers.
pub const ROOM: usize = PIECE as usize + 8192;
pub const ROOT: u64 = 1;

const VERSION: u32 = 7;
const MINOR: u32 = 31;
/// Reads side by side, writes over 4 KB, emptying at the opening, and
/// listings with everything about each file.
const WANTED: u32 = 1 | 1 << 3 | 1 << 5 | 1 << 13;
/// How long the kernel may keep what it was told, in seconds.
const KEPT: u64 = 2;

/// What is asked about the file or folder numbered [`Question::node`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Begin {
        major: u32,
        minor: u32,
        ahead: u32,
        flags: u32,
    },
    /// Numbers given out, and how often each is given back.
    Forget(Vec<(u64, u64)>),
    Look(String),
    Details,
    Set(Set),
    MakeFolder(String),
    Delete {
        name: String,
        folder: bool,
    },
    Rename {
        name: String,
        to: u64,
        new: String,
        replace: bool,
    },
    Open {
        flags: u32,
    },
    Create {
        name: String,
        flags: u32,
    },
    Read {
        file: u64,
        at: u64,
        len: u32,
    },
    Write {
        file: u64,
        at: u64,
        data: Vec<u8>,
    },
    Flush(u64),
    Close(u64),
    OpenFolder,
    List {
        file: u64,
        from: u64,
        room: u32,
        full: bool,
    },
    CloseFolder(u64),
    Space,
    /// Nothing is answered.
    Ignored,
    /// A name no Windows share can have.
    OddName,
    Unknown,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Set {
    pub size: Option<u64>,
    /// As Windows counts.
    pub read: Option<u64>,
    pub written: Option<u64>,
    pub now_read: bool,
    pub now_written: bool,
}

pub struct Question {
    pub unique: u64,
    pub node: u64,
    pub ask: Ask,
}

/// The names files may have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Names {
    /// Those a Windows share can have.
    Windows,
    /// Every name of this system.
    Any,
}

/// The names a question ends with, each with a 0 after it. `None` for one a
/// share cannot have: `\` and `:` would lead elsewhere there.
fn names<const N: usize>(bytes: &[u8], allowed: Names) -> Option<[String; N]> {
    let mut parts = bytes.split(|b| *b == 0);
    let mut out = [const { String::new() }; N];
    for name in &mut out {
        let text = std::str::from_utf8(parts.next()?).ok()?;
        let odd =
            |c: char| allowed == Names::Windows && (r#"\/:*?"<>|"#.contains(c) || c.is_control());
        if text.is_empty() || text.contains(odd) {
            return None;
        }
        *name = text.to_owned();
    }
    Some(out)
}

fn set(m: &[u8]) -> Option<Set> {
    let valid = m.u32(0)?;
    let time = |bit: u32, at: usize, nanos: usize| {
        let since = m.u64(at)?.checked_mul(10_000_000)?;
        let time = since.checked_add(u64::from(m.u32(nanos)?) / 100 + EPOCH)?;
        (valid & bit != 0).then_some(time)
    };
    Some(Set {
        size: (valid & 8 != 0).then_some(m.u64(16)?),
        read: time(16, 32, 56),
        written: time(32, 40, 60),
        now_read: valid & 128 != 0,
        now_written: valid & 256 != 0,
    })
}

/// An answer; an error code instead of a body where it did not work.
pub fn answer(unique: u64, done: Result<&[u8], i32>) -> Vec<u8> {
    let body = done.unwrap_or_default();
    Out::default()
        .u32(16 + body.len() as u32)
        .u32(done.err().map_or(0, i32::wrapping_neg) as u32)
        .u64(unique)
        .bytes(body)
        .0
}

/// The answer to [`Ask::Begin`]; `None` for a kernel too old or too new.
pub fn begin(major: u32, minor: u32, ahead: u32, flags: u32) -> Option<Vec<u8>> {
    if major != VERSION || minor < MINOR {
        return None;
    }
    let mut out = Out::default()
        .u32(VERSION)
        .u32(MINOR)
        .u32(ahead)
        .u32(flags & WANTED)
        // Questions waiting at once, and when to slow down.
        .u16(16)
        .u16(12)
        .u32(PIECE)
        // Times are exact to 100 ns.
        .u32(100)
        .0;
    out.resize(64, 0);
    Some(out)
}

/// Whose the files are shown as.
#[derive(Clone, Copy)]
pub struct Owner {
    pub user: u32,
    pub group: u32,
    /// Shown as files others may read too. Only this user gets into the
    /// folder all the same.
    pub all_read: bool,
}

fn attributes(out: Out, node: u64, f: &Found, owner: Owner) -> Out {
    let folder = f.attributes & FOLDER != 0;
    let mode = match (f.link, folder, owner.all_read) {
        (true, ..) => libc::S_IFLNK | 0o777,
        (_, true, false) => libc::S_IFDIR | 0o700,
        (_, true, true) => libc::S_IFDIR | 0o755,
        (_, false, false) => libc::S_IFREG | 0o600,
        (_, false, true) => libc::S_IFREG | 0o644,
    };
    let times = [f.accessed, f.written, f.changed].map(|t| t.saturating_sub(EPOCH));
    let size = if folder || f.link { 0 } else { f.size };
    let out = out.u64(node).u64(size).u64(size.div_ceil(512));
    let out = times.iter().fold(out, |o, t| o.u64(t / 10_000_000));
    let out = times
        .iter()
        .fold(out, |o, t| o.u32((t % 10_000_000) as u32 * 100));
    out.u32(mode)
        .u32(1)
        .u32(owner.user)
        .u32(owner.group)
        .u32(0)
        .u32(4096)
        .u32(0)
}

pub fn details(node: u64, f: &Found, owner: Owner) -> Vec<u8> {
    let out = Out::default().u64(KEPT).u64(0);
    attributes(out, node, f, owner).0
}

/// The length of [`entry`].
pub const ENTRY: usize = 128;

pub fn entry(node: u64, f: &Found, owner: Owner) -> Vec<u8> {
    let out = Out::default().u64(node).u64(0).u64(KEPT).u64(KEPT).u64(0);
    attributes(out, node, f, owner).0
}

pub fn opened(file: u64) -> Vec<u8> {
    Out::default().u64(file).u64(0).0
}

pub fn space(s: Space) -> Vec<u8> {
    let mut out = Out::default()
        .u64(s.total)
        .u64(s.free)
        .u64(s.free)
        .u64(0)
        .u64(0)
        .u32(s.unit)
        .u32(255)
        .u32(s.unit)
        .0;
    out.resize(80, 0);
    out
}

/// One line of a listing. `next`: where the listing goes on after it.
pub fn line(f: &Found, next: u64) -> Vec<u8> {
    let kind = match (f.link, f.attributes & FOLDER != 0) {
        (true, _) => libc::DT_LNK,
        (_, true) => libc::DT_DIR,
        _ => libc::DT_REG,
    };
    let mut out = Out::default()
        // Not known here: the number the file system's own library gives then.
        .u64(0xffff_ffff)
        .u64(next)
        .u32(f.name.len() as u32)
        .u32(kind.into())
        .bytes(f.name.as_bytes())
        .0;
    out.resize(out.len().next_multiple_of(8), 0);
    out
}

/// Lines `from` on of the listing of the folder at `path`, as many as `room`
/// holds. `full`: with everything about each file, which then has its number
/// given out.
pub fn lines(
    nodes: &mut Nodes,
    owner: Owner,
    path: &str,
    all: &[Found],
    from: u64,
    room: u32,
    full: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    for (n, found) in all.iter().enumerate().skip(from as usize) {
        let line = line(found, n as u64 + 1);
        let head = if full { ENTRY } else { 0 };
        if out.len() + head + line.len() > room as usize {
            break;
        }
        if full {
            let folder = found.attributes & FOLDER != 0 && !found.link;
            let node = nodes.give(&inside(path, &found.name), folder);
            out.extend(entry(node, found, owner));
        }
        out.extend(line);
    }
    out
}

/// The question in `m`; `None` when it is damaged.
pub fn question(m: &[u8], allowed: Names) -> Option<Question> {
    let (kind, unique, node) = (m.u32(4)?, m.u64(8)?, m.u64(16)?);
    let m = m.get(40..)?;
    let named = |from: usize| {
        let [name] = names::<1>(m.get(from..)?, allowed)?;
        Some(name)
    };
    let either = |ask: Option<Ask>| ask.unwrap_or(Ask::OddName);
    let ask = match kind {
        1 => either(named(0).map(Ask::Look)),
        2 => Ask::Forget(vec![(node, m.u64(0)?)]),
        3 => Ask::Details,
        4 => Ask::Set(set(m)?),
        9 => either(named(8).map(Ask::MakeFolder)),
        10 | 11 => {
            let folder = kind == 11;
            either(named(0).map(|name| Ask::Delete { name, folder }))
        }
        12 | 45 => {
            let flags = if kind == 45 { m.u32(8)? } else { 0 };
            let at = if kind == 45 { 16 } else { 8 };
            let to = m.u64(0)?;
            let replace = flags & 1 == 0;
            // Two names changed for each other: no server does it.
            let known = flags & !1 == 0;
            let two = names::<2>(m.get(at..)?, allowed);
            let rename = |[name, new]: [String; 2]| Ask::Rename {
                name,
                to,
                new,
                replace,
            };
            if known {
                either(two.map(rename))
            } else {
                Ask::Unknown
            }
        }
        14 => Ask::Open { flags: m.u32(0)? },
        35 => {
            let flags = m.u32(0)?;
            either(named(16).map(|name| Ask::Create { name, flags }))
        }
        15 => Ask::Read {
            file: m.u64(0)?,
            at: m.u64(8)?,
            len: m.u32(16)?.min(1 << 20),
        },
        16 => {
            let data = m.part(40, m.u32(16)? as usize)?.to_vec();
            Ask::Write {
                file: m.u64(0)?,
                at: m.u64(8)?,
                data,
            }
        }
        20 => Ask::Flush(m.u64(0)?),
        18 => Ask::Close(m.u64(0)?),
        27 => Ask::OpenFolder,
        28 | 44 => {
            let (file, from) = (m.u64(0)?, m.u64(8)?);
            Ask::List {
                file,
                from,
                room: m.u32(16)?.min(1 << 20),
                full: kind == 44,
            }
        }
        29 => Ask::CloseFolder(m.u64(0)?),
        17 => Ask::Space,
        26 => Ask::Begin {
            major: m.u32(0)?,
            minor: m.u32(4)?,
            ahead: m.u32(8)?,
            flags: m.u32(12)?,
        },
        42 => {
            let each =
                (0..m.u32(0)? as usize).map(|n| Some((m.u64(8 + n * 16)?, m.u64(16 + n * 16)?)));
            Ask::Forget(each.collect::<Option<_>>()?)
        }
        // A question nobody waits for any more; it is answered as usual.
        36 => Ask::Ignored,
        _ => Ask::Unknown,
    };
    Some(Question { unique, node, ask })
}
