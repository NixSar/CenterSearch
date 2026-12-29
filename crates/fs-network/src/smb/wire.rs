//! Reading and writing the numbers and texts of SMB messages. What a server
//! sent is never trusted: anything outside a message is `None`.

/// Little-endian numbers and parts of a message.
pub trait Bytes {
    fn part(&self, at: usize, len: usize) -> Option<&[u8]>;

    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.part(at, 2)?.try_into().ok()?))
    }

    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.part(at, 4)?.try_into().ok()?))
    }

    fn u64(&self, at: usize) -> Option<u64> {
        Some(u64::from_le_bytes(self.part(at, 8)?.try_into().ok()?))
    }
}

impl Bytes for [u8] {
    fn part(&self, at: usize, len: usize) -> Option<&[u8]> {
        self.get(at..at.checked_add(len)?)
    }
}

pub fn utf16(text: &str) -> Vec<u8> {
    text.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// A name a server sent; `None` when it is no text, or leads elsewhere.
pub fn name(bytes: &[u8]) -> Option<String> {
    let units = bytes.as_chunks::<2>().0.iter();
    let units: Vec<u16> = units.map(|u| u16::from_le_bytes(*u)).collect();
    let name = String::from_utf16(&units).ok()?;
    let plain = !name.is_empty() && !name.contains(['/', '\\', '\0']);
    (plain && name != "." && name != "..").then_some(name)
}

/// A message being written.
#[derive(Default)]
pub struct Out(pub Vec<u8>);

impl Out {
    pub fn u16(mut self, n: u16) -> Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    pub fn u32(mut self, n: u32) -> Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    pub fn u64(mut self, n: u64) -> Self {
        self.0.extend_from_slice(&n.to_le_bytes());
        self
    }

    pub fn bytes(mut self, bytes: &[u8]) -> Self {
        self.0.extend_from_slice(bytes);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_outside_a_message_is_read() {
        let m = &[1u8, 0, 2, 0][..];
        assert_eq!((m.u16(2), m.u32(0)), (Some(2), Some(0x2_0001)));
        assert_eq!((m.u16(3), m.u32(1), m.u64(0)), (None, None, None));
        assert_eq!(m.part(usize::MAX, 2), None);
    }

    #[test]
    fn a_name_never_leads_out_of_its_folder() {
        for bad in ["", ".", "..", "a/b", r"a\b", "a\0"] {
            assert_eq!(name(&utf16(bad)), None, "{bad:?}");
        }
        assert_eq!(name(&utf16("Grün 図.txt")).unwrap(), "Grün 図.txt");
        assert_eq!(name(&[0, 0xd8]), None);
    }
}
