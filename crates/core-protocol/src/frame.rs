//! How a message travels: a 4-byte little-endian length, then the message
//! packed with postcard.
//!
//! [`write_frame`] and [`read_frame`] work on any blocking channel. For
//! channels that hand over bytes in arbitrary pieces, feed them to a
//! [`FrameDecoder`].
//!
//! Each message type has its own size cap, [`Validate::MAX_FRAME`], never
//! more than [`MAX_FRAME_LEN`].
//!
//! A message can hold a password: every buffer one passes through here is
//! overwritten with zeros once the message is out of it.

use std::io::{self, Read, Write};
use std::marker::PhantomData;

use serde::Serialize;
use serde::de::DeserializeOwned;

use zeroize::{Zeroize, Zeroizing};

use crate::{ProtocolError, Validate};

/// Largest message of any type, without its length prefix: 16 MB.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Size of the length that comes before each message.
pub const LEN_PREFIX: usize = 4;

fn cap<T: Validate>() -> usize {
    T::MAX_FRAME.min(MAX_FRAME_LEN)
}

/// Bytes overwritten with zeros when they are dropped, and in the memory
/// they leave when they grow.
#[derive(Default)]
struct Wiped(Zeroizing<Vec<u8>>);

impl Wiped {
    /// Room for `more` bytes.
    fn reserve(&mut self, more: usize) {
        let need = self.0.len() + more;
        if need > self.0.capacity() {
            let room = need.max(self.0.capacity() * 2).max(256);
            let mut larger = Zeroizing::new(Vec::with_capacity(room));
            larger.extend_from_slice(&self.0);
            self.0 = larger;
        }
    }

    fn push_all(&mut self, bytes: &[u8]) {
        self.reserve(bytes.len());
        self.0.extend_from_slice(bytes);
    }
}

impl Extend<u8> for Wiped {
    fn extend<I: IntoIterator<Item = u8>>(&mut self, bytes: I) {
        for b in bytes {
            self.reserve(1);
            self.0.push(b);
        }
    }
}

/// Packs a message with its length in front, ready to send.
pub fn encode<T: Serialize + Validate>(msg: &T) -> Result<Zeroizing<Vec<u8>>, ProtocolError> {
    let mut out = Wiped::default();
    out.push_all(&[0; LEN_PREFIX]);
    let mut out = postcard::to_extend(msg, out)
        .map_err(ProtocolError::Encode)?
        .0;
    let len = out.len() - LEN_PREFIX;
    if len > cap::<T>() {
        return Err(ProtocolError::FrameTooLarge { len });
    }
    // Fits: MAX_FRAME_LEN is far below u32::MAX.
    out[..LEN_PREFIX].copy_from_slice(&(len as u32).to_le_bytes());
    Ok(out)
}

/// Reads one message from its bytes, without the length prefix, and checks it.
pub fn decode_payload<T: DeserializeOwned + Validate>(payload: &[u8]) -> Result<T, ProtocolError> {
    if payload.len() > cap::<T>() {
        return Err(ProtocolError::FrameTooLarge { len: payload.len() });
    }
    let (msg, rest) = postcard::take_from_bytes::<T>(payload).map_err(ProtocolError::Decode)?;
    if !rest.is_empty() {
        return Err(ProtocolError::TrailingBytes { extra: rest.len() });
    }
    msg.validate()?;
    Ok(msg)
}

/// Sends one message.
pub fn write_frame<W: Write, T: Serialize + Validate>(
    w: &mut W,
    msg: &T,
) -> Result<(), ProtocolError> {
    let frame = encode(msg)?;
    w.write_all(&frame)?;
    w.flush()?;
    Ok(())
}

/// Waits for one message, reads it and checks it.
///
/// Returns [`ProtocolError::Closed`] if the channel ends cleanly between two
/// messages, and [`ProtocolError::Truncated`] if it ends inside one. Memory
/// grows only as payload bytes actually arrive, so a peer that announces a
/// large message and then stalls holds almost nothing.
pub fn read_frame<R: Read, T: DeserializeOwned + Validate>(r: &mut R) -> Result<T, ProtocolError> {
    let mut prefix = [0u8; LEN_PREFIX];
    read_prefix(r, &mut prefix)?;
    let len = u32::from_le_bytes(prefix) as usize;
    if len > cap::<T>() {
        return Err(ProtocolError::FrameTooLarge { len });
    }
    let mut payload = Vec::new();
    r.take(len as u64).read_to_end(&mut payload)?;
    if payload.len() < len {
        return Err(ProtocolError::Truncated);
    }
    decode_payload(&payload)
}

fn read_prefix<R: Read>(r: &mut R, buf: &mut [u8; LEN_PREFIX]) -> Result<(), ProtocolError> {
    let mut filled = 0;
    while filled < LEN_PREFIX {
        match r.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Err(ProtocolError::Closed),
            Ok(0) => return Err(ProtocolError::Truncated),
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(ProtocolError::Io(e)),
        }
    }
    Ok(())
}

/// Collects bytes as they arrive and hands out whole messages of type `T`.
///
/// Bytes may be pushed in pieces of any size. Pushing is refused only while a
/// whole largest message of `T` is already waiting, which means the caller is
/// not taking messages out. After any error the connection must be closed: the remaining
/// bytes can no longer be trusted to line up with message boundaries.
pub struct FrameDecoder<T> {
    buf: Wiped,
    /// Start of the bytes not yet handed out.
    start: usize,
    _message: PhantomData<fn() -> T>,
}

impl<T> Default for FrameDecoder<T> {
    fn default() -> Self {
        Self {
            buf: Wiped::default(),
            start: 0,
            _message: PhantomData,
        }
    }
}

impl<T: DeserializeOwned + Validate> FrameDecoder<T> {
    pub fn new() -> Self {
        Self::default()
    }

    fn max_waiting() -> usize {
        LEN_PREFIX + cap::<T>()
    }

    /// Adds bytes received from the channel.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), ProtocolError> {
        if self.buffered() > Self::max_waiting() {
            return Err(ProtocolError::FrameTooLarge {
                len: self.buffered(),
            });
        }
        if self.start > 0 && self.start >= self.buf.0.len() / 2 {
            self.close_up();
        }
        self.buf.push_all(bytes);
        Ok(())
    }

    /// Moves what is not handed out yet to the front.
    fn close_up(&mut self) {
        let left = self.buffered();
        self.buf.0.copy_within(self.start.., 0);
        self.buf.0[left..].zeroize();
        self.buf.0.truncate(left);
        self.start = 0;
    }

    /// The next whole message, or `None` if it has not fully arrived yet.
    pub fn next_message(&mut self) -> Result<Option<T>, ProtocolError> {
        let pending = &self.buf.0[self.start..];
        let Some(prefix) = pending.first_chunk::<LEN_PREFIX>() else {
            return Ok(None);
        };
        let len = u32::from_le_bytes(*prefix) as usize;
        if len > cap::<T>() {
            return Err(ProtocolError::FrameTooLarge { len });
        }
        let end = LEN_PREFIX + len;
        if pending.len() < end {
            return Ok(None);
        }
        let result = decode_payload(&pending[LEN_PREFIX..end]);
        self.buf.0[self.start..self.start + end].zeroize();
        self.start += end;
        if self.start == self.buf.0.len() {
            self.buf.0.clear();
            self.start = 0;
        }
        result.map(Some)
    }

    /// Bytes received but not yet handed out as a message.
    pub fn buffered(&self) -> usize {
        self.buf.0.len() - self.start
    }

    /// The bytes not yet handed out, for a decoder of the next message type
    /// on the same channel (after the handshake).
    pub fn into_rest(mut self) -> Zeroizing<Vec<u8>> {
        self.close_up();
        self.buf.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::message::{ServiceToWorker, TrayRequest, WorkerToService};

    #[test]
    fn prefix_holds_payload_length() {
        let frame = encode(&ServiceToWorker::Ping { id: 7 }).unwrap();
        let len = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
        assert_eq!(len, frame.len() - LEN_PREFIX);
    }

    #[test]
    fn clean_end_is_closed_partial_prefix_is_truncated() {
        let mut empty: &[u8] = &[];
        assert!(matches!(
            read_frame::<_, ServiceToWorker>(&mut empty),
            Err(ProtocolError::Closed)
        ));
        let mut partial: &[u8] = &[1, 0];
        assert!(matches!(
            read_frame::<_, ServiceToWorker>(&mut partial),
            Err(ProtocolError::Truncated)
        ));
    }

    #[test]
    fn decoder_waits_for_whole_message() {
        let frame = encode(&WorkerToService::Pong { id: 3 }).unwrap();
        let mut d = FrameDecoder::<WorkerToService>::new();
        for b in &frame[..frame.len() - 1] {
            d.push(std::slice::from_ref(b)).unwrap();
            assert_eq!(d.next_message().unwrap(), None);
        }
        d.push(&frame[frame.len() - 1..]).unwrap();
        assert_eq!(
            d.next_message().unwrap(),
            Some(WorkerToService::Pong { id: 3 })
        );
        assert_eq!(d.buffered(), 0);
    }

    #[test]
    fn decoder_hands_out_many_messages_from_one_push() {
        let mut bytes = Vec::new();
        for id in 0..1000 {
            bytes.extend_from_slice(&encode(&WorkerToService::Pong { id }).unwrap());
        }
        let mut d = FrameDecoder::<WorkerToService>::new();
        d.push(&bytes).unwrap();
        for id in 0..1000 {
            assert_eq!(
                d.next_message().unwrap(),
                Some(WorkerToService::Pong { id })
            );
        }
        assert_eq!(d.next_message().unwrap(), None);
        assert_eq!(d.buffered(), 0);
    }

    #[test]
    fn a_message_is_wiped_once_it_is_out_of_the_buffer() {
        use crate::images::Password;
        let unlock = TrayRequest::UnlockImages {
            id: 1,
            password: Password("a secret text".into()),
        };
        let frame = encode(&unlock).unwrap();
        let mut d = FrameDecoder::<TrayRequest>::new();
        d.push(&frame).unwrap();
        // Part of the next message follows.
        d.push(&frame[..6]).unwrap();
        assert_eq!(d.next_message().unwrap(), Some(unlock));
        assert!(d.buf.0[..frame.len()].iter().all(|b| *b == 0));
        d.push(&frame[6..]).unwrap();
        assert_eq!(d.start, 0, "moved to the front");
        assert!(d.next_message().unwrap().is_some());
        assert_eq!(d.buffered(), 0);
    }

    #[test]
    fn decoder_takes_large_reads_but_refuses_to_hoard() {
        let mut d = FrameDecoder::<TrayRequest>::new();
        let mut big_read = Vec::new();
        while big_read.len() <= 4 * FrameDecoder::<TrayRequest>::max_waiting() {
            big_read.extend_from_slice(&encode(&TrayRequest::Cancel { query: 1 }).unwrap());
        }
        d.push(&big_read).unwrap();
        assert!(matches!(
            d.push(&[0]),
            Err(ProtocolError::FrameTooLarge { .. })
        ));
        while d.next_message().unwrap().is_some() {}
        d.push(&[0]).unwrap();
    }

    #[test]
    fn stray_bytes_after_message_refused() {
        let mut frame = encode(&WorkerToService::Pong { id: 3 }).unwrap();
        frame.push(0);
        let len = (frame.len() - LEN_PREFIX) as u32;
        frame[..4].copy_from_slice(&len.to_le_bytes());
        let mut r: &[u8] = &frame;
        assert!(matches!(
            read_frame::<_, WorkerToService>(&mut r),
            Err(ProtocolError::TrailingBytes { extra: 1 })
        ));
    }
}
