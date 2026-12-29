//! A share that is connected: signing in, listing folders and reading files.

use std::io;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::conn::{
    CLOSE, CREATE, Connection, HEADER, IOCTL, Keys, MORE_PROCESSING, NEGOTIATE, OK,
    QUERY_DIRECTORY, READ, Reply, SESSION_SETUP, TREE_CONNECT, odd,
};
use super::crypt::Cipher;
use super::ntlm::{self, User};
use super::wire::{Bytes, Out, name, utf16};

/// SMB 3.0, 3.0.2 and 3.1.1.
const DIALECTS: [u16; 3] = [0x300, 0x302, 0x311];
/// Encryption, the one capability used.
const CAN_ENCRYPT: u32 = 0x40;
const SIGNING: u16 = 1;

const NO_MORE_FILES: u32 = 0x8000_0006;
const NO_SUCH_FILE: u32 = 0xc000_000f;
const END_OF_FILE: u32 = 0xc000_0011;

/// The most one question asks for: 64 KB is allowed everywhere.
pub const PIECE: u32 = 65_536;

/// Names in one folder at most, and how long listing it may take: a server
/// could go on for ever.
const MOST_NAMES: usize = 5_000_000;
const LONGEST_LIST: Duration = Duration::from_secs(600);

/// Attributes: a folder, and a link or a stand-in.
pub const FOLDER: u32 = 0x10;
const REPARSE: u32 = 0x400;
/// A folder linked to another, a symbolic link.
const LINKS: [u32; 2] = [0xa000_0003, 0xa000_000c];

pub type FileId = [u8; 16];

/// A file or folder as the server tells of it. Times as Windows counts them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    pub size: u64,
    pub created: u64,
    pub accessed: u64,
    pub written: u64,
    pub changed: u64,
    pub attributes: u32,
    /// It leads to another folder or file.
    pub link: bool,
}

pub struct Share {
    pub(super) conn: Connection,
}

/// What the client offered and the server took.
struct Agreed {
    guid: [u8; 16],
    dialect: u16,
    capabilities: u32,
    server: [u8; 16],
    security: u16,
}

pub fn random<const N: usize>() -> io::Result<[u8; N]> {
    let mut out = [0; N];
    io::Read::read_exact(&mut std::fs::File::open("/dev/urandom")?, &mut out)?;
    Ok(out)
}

/// The reply, or the error its status stands for.
pub(super) fn fine(reply: Reply) -> io::Result<Vec<u8>> {
    match reply.status {
        OK => Ok(reply.message),
        status => Err(io::Error::from_raw_os_error(errno(status))),
    }
}

fn errno(status: u32) -> i32 {
    match status {
        // Wrong name or password, and what else is wrong with an account.
        0xc000_0064
        | 0xc000_006a
        | 0xc000_006d..=0xc000_0072
        | 0xc000_015b
        | 0xc000_0193
        | 0xc000_0224
        | 0xc000_0234 => libc::EKEYREJECTED,
        0xc000_0022 | 0xc000_00ca => libc::EACCES,
        // No such share, file or folder, or a name it cannot have.
        0xc000_000f | 0xc000_0033 | 0xc000_0034 | 0xc000_003a | 0xc000_00cc | 0xc000_00c9 => {
            libc::ENOENT
        }
        0xc000_0035 => libc::EEXIST,
        0xc000_007f | 0xc000_0044 => libc::ENOSPC,
        0xc000_0101 => libc::ENOTEMPTY,
        0xc000_0103 => libc::ENOTDIR,
        0xc000_00ba => libc::EISDIR,
        0xc000_0043 => libc::EBUSY,
        0xc000_00bb => libc::EOPNOTSUPP,
        // The session or the connection to the share is over.
        0xc000_0203 | 0xc000_035c | 0xc000_00c4 | 0xc000_020c => libc::ENOTCONN,
        _ => libc::EIO,
    }
}

/// Agrees on the version of SMB and on how messages are encrypted.
fn negotiate(conn: &mut Connection) -> io::Result<Agreed> {
    let guid = random()?;
    // The contexts begin at a multiple of 8.
    let at = HEADER as u32 + 48;
    let body = Out::default()
        .u16(36)
        .u16(DIALECTS.len() as u16)
        .u16(SIGNING)
        .u16(0)
        .u32(CAN_ENCRYPT)
        .bytes(&guid)
        .u32(at)
        .u16(2)
        .u16(0);
    let body = DIALECTS.iter().fold(body, |b, d| b.u16(*d));
    let body = body
        .bytes(&[0; 6])
        // The hash over the first messages: SHA-512, with a salt.
        .u16(1)
        .u16(38)
        .u32(0)
        .u16(1)
        .u16(32)
        .u16(1)
        .bytes(&random::<32>()?)
        .bytes(&[0; 2])
        // AES-128-GCM, else AES-128-CCM.
        .u16(2)
        .u16(6)
        .u32(0)
        .u16(2)
        .u16(2)
        .u16(1)
        .0;
    let reply = fine(conn.ask(NEGOTIATE, &body)?)?;
    let dialect = reply.u16(68).ok_or_else(odd)?;
    if !DIALECTS.contains(&dialect) {
        return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
    }
    conn.count(&reply);
    let capabilities = reply.u32(88).ok_or_else(odd)?;
    conn.cipher = if dialect == 0x311 {
        chosen_cipher(&reply)
    } else {
        (capabilities & CAN_ENCRYPT != 0).then_some(Cipher::Ccm)
    };
    let server = reply.part(72, 16).and_then(|g| g.try_into().ok());
    Ok(Agreed {
        guid,
        dialect,
        capabilities,
        server: server.ok_or_else(odd)?,
        security: reply.u16(66).ok_or_else(odd)?,
    })
}

/// What a 3.1.1 server chose to encrypt with, if anything.
fn chosen_cipher(reply: &[u8]) -> Option<Cipher> {
    let mut at = reply.u32(124)? as usize;
    for _ in 0..reply.u16(70)? {
        let (kind, len) = (reply.u16(at)?, reply.u16(at + 2)? as usize);
        if kind == 2 {
            return match reply.u16(at + 10)? {
                1 => Some(Cipher::Ccm),
                2 => Some(Cipher::Gcm),
                _ => None,
            };
        }
        at += (8 + len).next_multiple_of(8);
    }
    None
}

fn sign_in(conn: &mut Connection, dialect: u16, user: Option<&User>) -> io::Result<()> {
    let setup = |conn: &mut Connection, token: &[u8]| {
        let body = Out::default()
            .u16(25)
            .bytes(&[0, SIGNING as u8])
            .u32(0)
            .u32(0)
            .u16(HEADER as u16 + 24)
            .u16(token.len() as u16)
            .u64(0)
            .bytes(token)
            .0;
        conn.ask(SESSION_SETUP, &body)
    };
    let first = setup(conn, &ntlm::hello())?;
    if first.status != MORE_PROCESSING {
        return Err(io::Error::from_raw_os_error(match first.status {
            OK => libc::EPROTO,
            status => errno(status),
        }));
    }
    let first = first.message;
    conn.count(&first);
    conn.session = first.u64(40).ok_or_else(odd)?;
    let (at, len) = (first.u16(68), first.u16(70));
    let token = at.zip(len);
    let token = token.and_then(|(at, len)| first.part(at.into(), len.into()));
    let challenge = token.and_then(ntlm::challenge).ok_or_else(odd)?;
    let (answer, session) = ntlm::answer(&challenge, user, now(), random()?);
    let last = fine(setup(conn, &answer)?)?;
    let flags = last.u16(66).ok_or_else(odd)?;
    let Some(session) = session else {
        return Ok(());
    };
    // Let in as a guest or as nobody: the name or the password was not taken.
    if flags & 3 != 0 {
        return Err(io::Error::from_raw_os_error(libc::EKEYREJECTED));
    }
    conn.keys = Some(Keys::new(&session, dialect, &conn.hash));
    // Only who knows the password can have signed this. Another server is
    // not offered the proof again before the user signs in anew.
    if !conn.is_signed(&last) {
        return Err(io::Error::from_raw_os_error(libc::EKEYREJECTED));
    }
    if flags & 4 != 0 {
        encrypt(conn)?;
    }
    Ok(())
}

/// This computer's clock as Windows counts: 100 ns since 1601.
pub fn now() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let since = since.unwrap_or_default().as_nanos() / 100;
    since as u64 + EPOCH
}

/// From 1601 to 1970, in 100 ns.
pub const EPOCH: u64 = 116_444_736_000_000_000;

/// Asks a server older than 3.1.1, now that it has to sign, for what was
/// agreed before: somebody between could have changed that.
fn confirm(conn: &mut Connection, agreed: &Agreed) -> io::Result<()> {
    let asked = Out::default()
        .u32(CAN_ENCRYPT)
        .bytes(&agreed.guid)
        .u16(SIGNING)
        .u16(DIALECTS.len() as u16);
    let asked = DIALECTS.iter().fold(asked, |b, d| b.u16(*d)).0;
    let body = Out::default()
        .u16(57)
        .u16(0)
        .u32(0x0014_0204)
        .bytes(&[0xff; 16])
        .u32(HEADER as u32 + 56)
        .u32(asked.len() as u32)
        .u32(0)
        .u32(0)
        .u32(0)
        .u32(24)
        .u32(1)
        .u32(0)
        .bytes(&asked)
        .0;
    let reply = fine(conn.ask(IOCTL, &body)?)?;
    let same = Out::default()
        .u32(agreed.capabilities)
        .bytes(&agreed.server)
        .u16(agreed.security)
        .u16(agreed.dialect)
        .0;
    let at = reply.u32(96).ok_or_else(odd)?;
    if reply.part(at as usize, 24) != Some(&same) {
        conn.dead = true;
        return Err(odd());
    }
    Ok(())
}

/// Encrypts everything from now on.
fn encrypt(conn: &mut Connection) -> io::Result<()> {
    if conn.keys.is_none() || conn.cipher.is_none() {
        return Err(io::Error::from_raw_os_error(libc::EACCES));
    }
    conn.encrypt = true;
    Ok(())
}

impl Share {
    /// Connects `share` of `server`, which is at `address`. Without a user
    /// the share has to be open to everybody.
    pub fn connect(
        address: SocketAddr,
        server: &str,
        share: &str,
        user: Option<&User>,
    ) -> io::Result<Self> {
        let mut conn = Connection::to(address)?;
        let agreed = negotiate(&mut conn)?;
        sign_in(&mut conn, agreed.dialect, user)?;
        let path = utf16(&format!(r"\\{server}\{share}"));
        let body = Out::default()
            .u16(9)
            .u16(0)
            .u16(HEADER as u16 + 8)
            .u16(path.len() as u16)
            .bytes(&path)
            .0;
        let reply = fine(conn.ask(TREE_CONNECT, &body)?)?;
        conn.tree = reply.u32(36).ok_or_else(odd)?;
        // Printers and pipes are no folders.
        if reply.get(66) != Some(&1) {
            return Err(io::Error::from_raw_os_error(libc::ENOTDIR));
        }
        if reply.u32(68).ok_or_else(odd)? & 0x8000 != 0 {
            encrypt(&mut conn)?;
        }
        if agreed.dialect != 0x311 && conn.keys.is_some() {
            confirm(&mut conn, &agreed)?;
        }
        Ok(Self { conn })
    }

    /// Nothing can be asked any more; it has to be connected again.
    pub fn is_dead(&self) -> bool {
        self.conn.dead
    }

    /// Opens what is at `path`, with `\` between the names, for reading.
    /// `folder`: whether it has to be one; `None` takes either, a link as
    /// itself, and only to look at it.
    pub fn open(&mut self, path: &str, folder: Option<bool>) -> io::Result<(FileId, Found)> {
        let (access, options) = match folder {
            Some(true) => (0x10_0081, 1),
            Some(false) => (0x12_0089, 0x40),
            None => (0x10_0080, 0x20_0000),
        };
        // Only what is there.
        self.create(path, access, 1, options)
    }

    pub(super) fn create(
        &mut self,
        path: &str,
        access: u32,
        make: u32,
        options: u32,
    ) -> io::Result<(FileId, Found)> {
        let name = utf16(path);
        let body = Out::default()
            .u16(57)
            .bytes(&[0, 0])
            // As the user, without oplock.
            .u32(2)
            .u64(0)
            .u64(0)
            .u32(access)
            .u32(0)
            // Others may read, write and delete it meanwhile.
            .u32(7)
            .u32(make)
            .u32(options)
            .u16(HEADER as u16 + 56)
            .u16(name.len() as u16)
            .u64(0)
            .bytes(if name.is_empty() { &[0] } else { &name })
            .0;
        let reply = fine(self.conn.ask(CREATE, &body)?)?;
        let read = || {
            let id: FileId = reply.part(128, 16)?.try_into().ok()?;
            let found = Found {
                name: String::new(),
                created: reply.u64(72)?,
                accessed: reply.u64(80)?,
                written: reply.u64(88)?,
                changed: reply.u64(96)?,
                size: reply.u64(112)?,
                attributes: reply.u32(120)?,
                ..Found::default()
            };
            Some((id, found))
        };
        read().ok_or_else(odd)
    }

    pub fn close(&mut self, file: &FileId) -> io::Result<()> {
        let body = Out::default().u16(24).u16(0).u32(0).bytes(file).0;
        fine(self.conn.ask(CLOSE, &body)?).map(drop)
    }

    /// What is at `path`.
    pub fn look(&mut self, path: &str) -> io::Result<Found> {
        let (file, mut found) = self.open(path, None)?;
        if found.attributes & REPARSE != 0 {
            found.link = LINKS.contains(&self.tag(&file)?);
        }
        self.close(&file)?;
        Ok(found)
    }

    /// Everything in the folder at `path`.
    pub fn list(&mut self, path: &str) -> io::Result<Vec<Found>> {
        let (file, _) = self.open(path, Some(true))?;
        let mut out = Vec::new();
        let start = Instant::now();
        let done = loop {
            match self.more(&file, &mut out) {
                Ok(true) if out.len() > MOST_NAMES || start.elapsed() > LONGEST_LIST => {
                    break Err(io::Error::from_raw_os_error(libc::EOVERFLOW));
                }
                Ok(true) => {}
                Ok(false) => break Ok(out),
                Err(e) => break Err(e),
            }
        };
        if !self.is_dead() {
            self.close(&file)?;
        }
        done
    }

    /// The next names of an open folder; whether there can be more.
    fn more(&mut self, folder: &FileId, out: &mut Vec<Found>) -> io::Result<bool> {
        let every = utf16("*");
        let body = Out::default()
            .u16(33)
            // With the kind of a link.
            .bytes(&[3, 0])
            .u32(0)
            .bytes(folder)
            .u16(HEADER as u16 + 32)
            .u16(every.len() as u16)
            .u32(PIECE)
            .bytes(&every)
            .0;
        let reply = self.conn.ask(QUERY_DIRECTORY, &body)?;
        if [NO_MORE_FILES, NO_SUCH_FILE].contains(&reply.status) {
            return Ok(false);
        }
        let reply = fine(reply)?;
        let at = reply.u16(66).ok_or_else(odd)? as usize;
        let len = reply.u32(68).ok_or_else(odd)? as usize;
        // It would never end.
        if len == 0 {
            return Err(odd());
        }
        entries(reply.part(at, len).ok_or_else(odd)?, out).ok_or_else(odd)?;
        Ok(true)
    }

    /// Up to `len` bytes from `at`; fewer only at the end of the file.
    pub fn read(&mut self, file: &FileId, at: u64, len: u32) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        while (out.len() as u32) < len {
            let left = (len - out.len() as u32).min(PIECE);
            let body = Out::default()
                .u16(49)
                .bytes(&[HEADER as u8 + 16, 0])
                .u32(left)
                .u64(at.saturating_add(out.len() as u64))
                .bytes(file)
                .bytes(&[0; 17])
                .0;
            let reply = self.conn.ask(READ, &body)?;
            if reply.status == END_OF_FILE {
                break;
            }
            let reply = fine(reply)?;
            let from = *reply.get(66).ok_or_else(odd)? as usize;
            let got = reply.u32(68).ok_or_else(odd)?;
            if got == 0 || got > left {
                break;
            }
            out.extend_from_slice(reply.part(from, got as usize).ok_or_else(odd)?);
        }
        Ok(out)
    }
}

/// The files in one answer to a listing; `None` when it is damaged.
fn entries(list: &[u8], out: &mut Vec<Found>) -> Option<()> {
    let mut rest = list;
    while !rest.is_empty() {
        let len = rest.u32(60)? as usize;
        // A name this computer cannot have is left out.
        if let Some(name) = name(rest.part(94, len)?) {
            out.push(Found {
                name,
                created: rest.u64(8)?,
                accessed: rest.u64(16)?,
                written: rest.u64(24)?,
                changed: rest.u64(32)?,
                size: rest.u64(40)?,
                attributes: rest.u32(56)?,
                // For these the kind of link is where a size is otherwise.
                link: rest.u32(56)? & REPARSE != 0 && LINKS.contains(&rest.u32(64)?),
            });
        }
        match rest.u32(0)? as usize {
            0 => break,
            step => rest = rest.get(step..)?,
        }
    }
    Some(())
}

#[cfg(test)]
#[path = "share_tests.rs"]
mod tests;
