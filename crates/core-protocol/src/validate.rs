use crate::ProtocolError;

/// Checks a received message against its limits.
///
/// Decoding only proves the bytes have the right shape. This proves the
/// values make sense: string lengths, counts, ranges, finite numbers.
/// [`crate::frame`] calls it on every message it reads.
pub trait Validate {
    /// Largest packed size of this message type. A frame claiming more is
    /// refused before any of it is read. Each type sets this near its largest
    /// real message, because counts are only checked after decoding and a
    /// few wire bytes can unpack into many bytes of memory.
    const MAX_FRAME: usize = crate::frame::MAX_FRAME_LEN;

    fn validate(&self) -> Result<(), ProtocolError>;
}

pub(crate) fn text(s: &str, max_bytes: usize, what: &'static str) -> Result<(), ProtocolError> {
    if s.len() > max_bytes {
        return Err(ProtocolError::Invalid(what));
    }
    Ok(())
}

pub(crate) fn non_empty_text(
    s: &str,
    max_bytes: usize,
    what: &'static str,
) -> Result<(), ProtocolError> {
    if s.is_empty() {
        return Err(ProtocolError::Invalid(what));
    }
    text(s, max_bytes, what)
}

pub(crate) fn count<T>(items: &[T], max: usize, what: &'static str) -> Result<(), ProtocolError> {
    if items.len() > max {
        return Err(ProtocolError::Invalid(what));
    }
    Ok(())
}

/// A share, score or coordinate: finite and within 0..=1.
pub(crate) fn unit(x: f32, what: &'static str) -> Result<(), ProtocolError> {
    if !x.is_finite() || !(0.0..=1.0).contains(&x) {
        return Err(ProtocolError::Invalid(what));
    }
    Ok(())
}
