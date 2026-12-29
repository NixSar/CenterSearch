//! The model pack: every model file and character list in one `.csocr`
//! file. The text-line model is `det.param` and `det.bin`; a script's
//! reading model is `<script>.param`, `<script>.bin` and `<script>.dict`
//! (its characters, one per row). A pack for the NPU has `det.onnx` and
//! `<script>.onnx` in place of the `.param` and `.bin` files.

use std::collections::BTreeMap;

const MAGIC: &[u8; 8] = b"CSOCR 1\n";
/// The most files a pack holds, and the longest name of one.
const MAX_FILES: usize = 64;
const MAX_NAME: usize = 64;

/// The files of a pack, by name.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Pack {
    files: BTreeMap<String, Vec<u8>>,
}

impl Pack {
    pub fn add(&mut self, name: &str, bytes: Vec<u8>) {
        self.files.insert(name.to_owned(), bytes);
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name).map(Vec::as_slice)
    }

    /// A file that must be there, as text.
    pub fn text(&self, name: &str) -> Result<&str, String> {
        let bytes = self.get(name).ok_or_else(|| missing(name))?;
        std::str::from_utf8(bytes).map_err(|_| format!("The model file's {name} is damaged."))
    }

    /// A file that must be there.
    pub fn bytes(&self, name: &str) -> Result<&[u8], String> {
        self.get(name).ok_or_else(|| missing(name))
    }

    /// The pack as one file's contents.
    pub fn write(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend((self.files.len() as u32).to_le_bytes());
        for (name, bytes) in &self.files {
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(name.as_bytes());
            out.extend((bytes.len() as u64).to_le_bytes());
            out.extend(bytes);
        }
        out
    }

    /// Reads what [`Pack::write`] made. Anything else is refused.
    pub fn read(mut from: &[u8]) -> Result<Self, String> {
        let damaged = || "This is not a CenterSearch OCR model file, or it is damaged.".to_owned();
        let mut take = |n: usize| -> Result<&[u8], String> {
            if from.len() < n {
                return Err(damaged());
            }
            let (head, rest) = from.split_at(n);
            from = rest;
            Ok(head)
        };
        if take(MAGIC.len())? != MAGIC {
            return Err(damaged());
        }
        let count = u32::from_le_bytes(take(4)?.try_into().map_err(|_| damaged())?) as usize;
        if count > MAX_FILES {
            return Err(damaged());
        }
        let mut pack = Self::default();
        for _ in 0..count {
            let name_len = u16::from_le_bytes(take(2)?.try_into().map_err(|_| damaged())?) as usize;
            if name_len == 0 || name_len > MAX_NAME {
                return Err(damaged());
            }
            let name = std::str::from_utf8(take(name_len)?)
                .map_err(|_| damaged())?
                .to_owned();
            let len = u64::from_le_bytes(take(8)?.try_into().map_err(|_| damaged())?);
            let len = usize::try_from(len).map_err(|_| damaged())?;
            let bytes = take(len)?.to_vec();
            if pack.files.insert(name, bytes).is_some() {
                return Err(damaged());
            }
        }
        if !from.is_empty() {
            return Err(damaged());
        }
        Ok(pack)
    }
}

fn missing(name: &str) -> String {
    format!("The model file has no {name}.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Pack {
        let mut pack = Pack::default();
        pack.add("det.param", b"7767517\n".to_vec());
        pack.add("det.bin", vec![0, 1, 2, 255]);
        pack.add("latin.dict", "a\nč\n".as_bytes().to_vec());
        pack
    }

    #[test]
    fn a_pack_written_is_read_back_the_same() {
        let pack = sample();
        let read = Pack::read(&pack.write()).unwrap();
        assert_eq!(read, pack);
        assert_eq!(read.text("latin.dict").unwrap(), "a\nč\n");
        assert_eq!(read.bytes("det.bin").unwrap(), [0, 1, 2, 255]);
        assert!(read.bytes("korean.bin").unwrap_err().contains("korean.bin"));
    }

    #[test]
    fn a_damaged_pack_is_refused() {
        let good = sample().write();
        assert!(Pack::read(b"").is_err());
        assert!(Pack::read(b"GGUF....").is_err());
        assert!(Pack::read(&good[..good.len() - 1]).is_err(), "cut short");
        let mut longer = good.clone();
        longer.push(0);
        assert!(Pack::read(&longer).is_err(), "bytes after the end");
        let mut many = good.clone();
        many[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(Pack::read(&many).is_err(), "too many files");
        let mut huge = good;
        // The first file's length field: after magic, count, name length
        // and the name "det.bin".
        let at = 8 + 4 + 2 + "det.bin".len();
        huge[at..at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(Pack::read(&huge).is_err(), "a length past the end");
    }
}
