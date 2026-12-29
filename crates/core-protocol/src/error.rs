use std::fmt;
use std::io;

/// Everything that can go wrong while sending or receiving a message.
///
/// Any of these on a connection means the other side is broken or hostile:
/// the receiver closes the connection.
#[derive(Debug)]
pub enum ProtocolError {
    /// The channel itself failed.
    Io(io::Error),
    /// The other side closed the channel between two messages.
    Closed,
    /// The channel ended in the middle of a message.
    Truncated,
    /// A message is larger than [`crate::frame::MAX_FRAME_LEN`].
    FrameTooLarge { len: usize },
    /// The bytes are not a valid message of the expected type.
    Decode(postcard::Error),
    /// The message could not be packed.
    Encode(postcard::Error),
    /// A valid message was followed by bytes that belong to no message.
    TrailingBytes { extra: usize },
    /// The message decoded, but a field breaks its limits.
    Invalid(&'static str),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "channel error: {e}"),
            Self::Closed => f.write_str("channel closed"),
            Self::Truncated => f.write_str("channel ended in the middle of a message"),
            Self::FrameTooLarge { len } => write!(f, "message of {len} bytes is over the limit"),
            Self::Decode(e) => write!(f, "message could not be read: {e}"),
            Self::Encode(e) => write!(f, "message could not be packed: {e}"),
            Self::TrailingBytes { extra } => write!(f, "{extra} stray bytes after a message"),
            Self::Invalid(what) => write!(f, "invalid message: {what}"),
        }
    }
}

impl std::error::Error for ProtocolError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::Decode(e) | Self::Encode(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for ProtocolError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
