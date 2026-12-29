//! Messages over a [`Connection`].

use std::thread;
use std::time::{Duration, Instant};

use core_protocol::frame::{FrameDecoder, encode};
use core_protocol::{ProtocolError, Validate};
use serde::Serialize;
use serde::de::DeserializeOwned;
use zeroize::{Zeroize, Zeroizing};

use crate::{Connection, Readout};

/// How long [`Framed::wait`] sleeps between looks at the channel.
const NAP: Duration = Duration::from_millis(2);
/// The same for [`Framed::wait_brisk`] once nothing has come for a while.
const SLOW_NAP: Duration = Duration::from_millis(10);

/// A connection that sends any message and receives messages of type `In`.
pub struct Framed<In> {
    conn: Connection,
    decoder: FrameDecoder<In>,
    buf: Vec<u8>,
    closed: bool,
}

impl<In: DeserializeOwned + Validate> Framed<In> {
    pub fn new(conn: Connection) -> Self {
        Self {
            conn,
            decoder: FrameDecoder::new(),
            buf: vec![0; 64 * 1024],
            closed: false,
        }
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// The same channel, now receiving messages of type `Next`. Bytes
    /// already received are kept.
    pub fn switch<Next: DeserializeOwned + Validate>(self) -> Result<Framed<Next>, ProtocolError> {
        let mut decoder = FrameDecoder::new();
        decoder.push(&self.decoder.into_rest())?;
        Ok(Framed {
            conn: self.conn,
            decoder,
            buf: self.buf,
            closed: self.closed,
        })
    }

    /// See [`Connection::set_write_limit`].
    pub fn set_write_limit(&mut self, limit: Duration) {
        self.conn.set_write_limit(limit);
    }

    /// See [`Connection::set_abort`].
    pub fn set_abort(&mut self, flag: std::sync::Arc<std::sync::atomic::AtomicBool>) {
        self.conn.set_abort(flag);
    }

    /// Whether the other side closed the channel.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn send<T: Serialize + Validate>(&mut self, msg: &T) -> Result<(), ProtocolError> {
        let frame = encode(msg)?;
        self.conn.write_all(&frame)?;
        Ok(())
    }

    /// Several messages in one write, so they arrive together.
    pub fn send_many<T: Serialize + Validate>(&mut self, msgs: &[T]) -> Result<(), ProtocolError> {
        let frames: Vec<_> = msgs.iter().map(encode).collect::<Result<_, _>>()?;
        let mut out = Zeroizing::new(Vec::with_capacity(frames.iter().map(|f| f.len()).sum()));
        for f in &frames {
            out.extend_from_slice(f);
        }
        self.conn.write_all(&out)?;
        Ok(())
    }

    /// The next whole message if one has arrived; `None` otherwise.
    /// Reads whatever is waiting first. Any error means the connection is
    /// to be closed.
    pub fn poll(&mut self) -> Result<Option<In>, ProtocolError> {
        if let Some(m) = self.decoder.next_message()? {
            return Ok(Some(m));
        }
        while !self.closed {
            match self.conn.read_ready(&mut self.buf)? {
                Readout::Data(n) => {
                    let pushed = self.decoder.push(&self.buf[..n]);
                    self.buf[..n].zeroize();
                    pushed?;
                    if let Some(m) = self.decoder.next_message()? {
                        return Ok(Some(m));
                    }
                }
                Readout::Nothing => break,
                Readout::Closed => self.closed = true,
            }
        }
        if self.closed && self.decoder.buffered() > 0 {
            return Err(ProtocolError::Truncated);
        }
        Ok(None)
    }

    /// Waits up to `timeout` for the next message.
    pub fn wait(&mut self, timeout: Duration) -> Result<In, ProtocolError> {
        self.wait_with(timeout, &mut |_| thread::sleep(NAP))
    }

    /// The same, for two programs that ask and answer many times in a row:
    /// a message that comes at once is taken at once, and the longer none
    /// comes the seldomer the channel is looked at.
    pub fn wait_brisk(&mut self, timeout: Duration) -> Result<In, ProtocolError> {
        self.wait_with(timeout, &mut |waited| match waited.as_millis() {
            0 => thread::yield_now(),
            1..100 => thread::sleep(NAP),
            _ => thread::sleep(SLOW_NAP),
        })
    }

    fn wait_with(
        &mut self,
        timeout: Duration,
        pause: &mut dyn FnMut(Duration),
    ) -> Result<In, ProtocolError> {
        let start = Instant::now();
        loop {
            if let Some(m) = self.poll()? {
                return Ok(m);
            }
            if self.closed {
                return Err(ProtocolError::Closed);
            }
            let waited = start.elapsed();
            if waited >= timeout {
                return Err(ProtocolError::Io(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "no message in time",
                )));
            }
            pause(waited);
        }
    }
}
