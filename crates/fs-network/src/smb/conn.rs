//! A connection to one share: SMB 3.0 to 3.1.1, one question at a time.
//! With a user, every answer is signed or encrypted, or it is refused.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha512};
use zeroize::Zeroizing;

use super::crypt::{Cipher, Key, cmac, derive, same};
use super::wire::{Bytes, Out};

pub const PORT: u16 = 445;
const CONNECT_LIMIT: Duration = Duration::from_secs(4);
/// How long the server may say nothing.
const SILENCE_LIMIT: Duration = Duration::from_secs(10);
/// How long one answer may take in all.
const ANSWER_LIMIT: Duration = Duration::from_secs(40);

pub const HEADER: usize = 64;
/// Header of an encrypted message.
const SEALED_HEADER: usize = 52;
/// The largest answer taken: 64 KB asked for at most, and room to spare.
const MOST: usize = 1 << 20;

const SIGNED: u32 = 8;

pub const NEGOTIATE: u16 = 0;
pub const SESSION_SETUP: u16 = 1;
pub const TREE_CONNECT: u16 = 3;
pub const CREATE: u16 = 5;
pub const CLOSE: u16 = 6;
pub const FLUSH: u16 = 7;
pub const READ: u16 = 8;
pub const WRITE: u16 = 9;
pub const IOCTL: u16 = 11;
pub const ECHO: u16 = 13;
pub const QUERY_DIRECTORY: u16 = 14;
pub const QUERY_INFO: u16 = 16;
pub const SET_INFO: u16 = 17;

pub const OK: u32 = 0;
const PENDING: u32 = 0x103;
pub const MORE_PROCESSING: u32 = 0xc000_0016;

pub struct Keys {
    sign: Zeroizing<Key>,
    seal: Zeroizing<Key>,
    open: Zeroizing<Key>,
}

impl Keys {
    /// The keys of a session; `hash` is over the messages that began it
    /// (3.1.1).
    pub fn new(session: &Key, dialect: u16, hash: &[u8; 64]) -> Self {
        let key = |label: &[u8], context: &[u8]| Zeroizing::new(derive(session, label, context));
        if dialect == 0x311 {
            Self {
                sign: key(b"SMBSigningKey\0", hash),
                seal: key(b"SMBC2SCipherKey\0", hash),
                open: key(b"SMBS2CCipherKey\0", hash),
            }
        } else {
            Self {
                sign: key(b"SMB2AESCMAC\0", b"SmbSign\0"),
                seal: key(b"SMB2AESCCM\0", b"ServerIn \0"),
                open: key(b"SMB2AESCCM\0", b"ServerOut\0"),
            }
        }
    }
}

pub struct Connection {
    stream: TcpStream,
    message: u64,
    pub session: u64,
    pub tree: u32,
    pub cipher: Option<Cipher>,
    pub keys: Option<Keys>,
    /// Everything is encrypted: the server wants it.
    pub encrypt: bool,
    /// Over the messages so far, until there are keys.
    pub hash: [u8; 64],
    /// Of the encrypted messages sent: never the same twice with one key.
    nonce: u64,
    /// The connection is of no use any more.
    pub dead: bool,
}

/// An answer: its status and all of it, header included.
pub struct Reply {
    pub status: u32,
    pub message: Vec<u8>,
}

/// `message` encrypted, with the header it is sent under.
fn seal(cipher: Cipher, keys: &Keys, nonce: u64, session: u64, message: &[u8]) -> Vec<u8> {
    let mut number = [0; 16];
    number[..8].copy_from_slice(&nonce.to_le_bytes());
    let head = Out::default()
        .bytes(&number)
        .u32(message.len() as u32)
        .u16(0)
        .u16(1)
        .u64(session)
        .0;
    let (sealed, tag) = cipher.seal(&keys.seal, &number, &head, message);
    [&b"\xfdSMB"[..], &tag, &head, &sealed].concat()
}

/// The server sent what makes no sense, or what it did not sign.
pub fn odd() -> io::Error {
    io::Error::from_raw_os_error(libc::EPROTO)
}

/// The next message, as it came: whole before `until`.
fn take(from: &mut impl Read, until: Instant) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    fill(from, &mut len, until)?;
    let len = u32::from_be_bytes(len) as usize;
    if !(HEADER..=MOST).contains(&len) {
        return Err(odd());
    }
    let mut message = vec![0; len];
    fill(from, &mut message, until)?;
    Ok(message)
}

fn fill(from: &mut impl Read, mut rest: &mut [u8], until: Instant) -> io::Result<()> {
    while !rest.is_empty() {
        if Instant::now() >= until {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        match from.read(rest) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => rest = &mut rest[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Connection {
    pub fn to(address: SocketAddr) -> io::Result<Self> {
        let stream = TcpStream::connect_timeout(&address, CONNECT_LIMIT)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(SILENCE_LIMIT))?;
        stream.set_write_timeout(Some(SILENCE_LIMIT))?;
        Ok(Self {
            stream,
            message: 0,
            session: 0,
            tree: 0,
            cipher: None,
            keys: None,
            encrypt: false,
            hash: [0; 64],
            nonce: 0,
            dead: false,
        })
    }

    /// Asks and waits for the answer. After an error the connection is
    /// dead: what comes next on it could belong to an earlier question.
    pub fn ask(&mut self, command: u16, body: &[u8]) -> io::Result<Reply> {
        if self.dead {
            return Err(io::Error::from_raw_os_error(libc::ENOTCONN));
        }
        let done = self.exchange(command, body);
        self.dead = done.is_err();
        // A socket's own time limit is "try again" on Linux.
        done.map_err(|e| match e.kind() {
            io::ErrorKind::WouldBlock => io::Error::from_raw_os_error(libc::ETIMEDOUT),
            io::ErrorKind::UnexpectedEof => io::Error::from_raw_os_error(libc::ENOTCONN),
            _ => e,
        })
    }

    fn exchange(&mut self, command: u16, body: &[u8]) -> io::Result<Reply> {
        let id = self.message;
        self.message += 1;
        let signed = self.keys.is_some() && !self.encrypt;
        let mut message = Out::default()
            .bytes(b"\xfeSMB")
            .u16(HEADER as u16)
            .u16(1)
            .u32(0)
            .u16(command)
            .u16(64)
            .u32(if signed { SIGNED } else { 0 })
            .u32(0)
            .u64(id)
            .u32(0)
            .u32(self.tree)
            .u64(self.session)
            .bytes(&[0; 16])
            .bytes(body)
            .0;
        if let Some(keys) = &self.keys {
            if self.encrypt {
                self.nonce += 1;
                let cipher = self.cipher.ok_or_else(odd)?;
                message = seal(cipher, keys, self.nonce, self.session, &message);
            } else {
                let tag = cmac(&keys.sign, &[&message]);
                message[48..64].copy_from_slice(&tag);
            }
        }
        if command <= SESSION_SETUP {
            self.count(&message);
        }
        let len = (message.len() as u32).to_be_bytes();
        self.stream.write_all(&[&len[..], &message].concat())?;
        let start = Instant::now();
        while start.elapsed() < ANSWER_LIMIT {
            let message = take(&mut self.stream, start + ANSWER_LIMIT)?;
            let (message, opened) = self.opened(message)?;
            // Others are notices of the server.
            if message.u64(24) != Some(id) {
                continue;
            }
            let status = message.u32(8).ok_or_else(odd)?;
            if status == PENDING {
                continue;
            }
            if !opened && self.keys.is_some() && !self.is_signed(&message) {
                return Err(odd());
            }
            return Ok(Reply { status, message });
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    /// The message, decrypted where it was encrypted, and whether it was.
    fn opened(&self, message: Vec<u8>) -> io::Result<(Vec<u8>, bool)> {
        if message.starts_with(b"\xfeSMB") && !self.encrypt {
            return Ok((message, false));
        }
        let (Some(keys), Some(cipher)) = (&self.keys, self.cipher) else {
            return Err(odd());
        };
        if !message.starts_with(b"\xfdSMB") || message.len() < SEALED_HEADER + HEADER {
            return Err(odd());
        }
        let (head, sealed) = message.split_at(SEALED_HEADER);
        let tag = head[4..20].try_into().map_err(|_| odd())?;
        let nonce = head[20..36].try_into().map_err(|_| odd())?;
        let inner = cipher.open(&keys.open, &nonce, &head[20..], sealed, &tag);
        match inner {
            Some(inner) if inner.starts_with(b"\xfeSMB") => Ok((inner, true)),
            _ => Err(odd()),
        }
    }

    /// Whether the server signed the message with this session's key.
    pub fn is_signed(&self, message: &[u8]) -> bool {
        let Some(keys) = &self.keys else {
            return false;
        };
        let Some(Ok(tag)) = message.part(48, 16).map(TryInto::try_into) else {
            return false;
        };
        let own = cmac(&keys.sign, &[&message[..48], &[0; 16], &message[64..]]);
        message.u32(16).is_some_and(|flags| flags & SIGNED != 0) && same(&own, &tag)
    }

    /// Adds a message to the hash the keys of 3.1.1 are made with.
    pub fn count(&mut self, message: &[u8]) {
        let mut hash = Sha512::new();
        hash.update(self.hash);
        hash.update(message);
        self.hash = hash.finalize().into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives one byte at a time, as slowly as it likes.
    struct Slow(Duration);

    impl Read for Slow {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            std::thread::sleep(self.0);
            buf[0] = 0;
            Ok(1)
        }
    }

    #[test]
    fn a_server_that_sends_byte_by_byte_is_given_up() {
        let start = Instant::now();
        let mut long = vec![0; MOST];
        let until = start + Duration::from_millis(50);
        let ended = fill(&mut Slow(Duration::from_millis(5)), &mut long, until);
        assert_eq!(ended.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(start.elapsed() < Duration::from_secs(5));

        let message = [&[0, 0, 0, 64][..], &[7; 64]].concat();
        let until = Instant::now() + ANSWER_LIMIT;
        assert_eq!(take(&mut &message[..], until).unwrap(), [7; 64]);
        assert!(take(&mut &message[..60], until).is_err());
    }
}
