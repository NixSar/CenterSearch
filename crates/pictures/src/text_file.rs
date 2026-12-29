//! A text file for the preview pane, read in parts, so that one of any size
//! is there at once.

use std::io::{self, Read, SeekFrom};

use encoding_rs::{EUC_JP, Encoding, GB18030, GBK, SHIFT_JIS, UTF_8, UTF_16BE, UTF_16LE};
use pictures::encoding::{encoding_of, reads_as_text};
use preview::text::places;
use preview::{Ask, MAX_WHOLE_TEXT, Told, pack};

use crate::{Asks, Bytes, NOT_READ, markdown, tell};

/// A part begins after the first line end at or after its place in the
/// file, so none needs the ones before it.
const PART: u64 = 32 * 1024;
/// Whether it is text is told by this much of the file, and its encoding by
/// this much.
const LOOK: u64 = 64 * 1024;
const LOOK_FURTHER: u64 = 1024 * 1024;
/// A match is looked for in this many parts: more than what is stored of a
/// file takes.
const PARTS_SEARCHED: u32 = 1024;

pub struct TextFile {
    file: Box<dyn Bytes>,
    size: u64,
    /// The text begins here, after a byte order mark.
    start: u64,
    /// `None`: only plain ASCII was met so far; each part tells its own.
    encoding: Option<&'static Encoding>,
}

fn is_wide(encoding: Option<&'static Encoding>) -> bool {
    encoding.is_some_and(|e| e == UTF_16LE || e == UTF_16BE)
}

/// How many bytes the letter at the start has, in an older East Asian
/// encoding.
fn letter(encoding: &'static Encoding, bytes: &[u8]) -> usize {
    let second = bytes.get(1).copied().unwrap_or(0);
    match bytes.first() {
        None | Some(..=0x80 | 0xFF) => 1,
        // Half as wide, each a byte.
        Some(0xA0..=0xDF) if encoding == SHIFT_JIS => 1,
        Some(0x8F) if encoding == EUC_JP => 3,
        Some(_) if matches!(second, 0x30..=0x39) && (encoding == GBK || encoding == GB18030) => 4,
        // Damaged: the next byte stands alone.
        Some(_) if second < 0x40 => 1,
        Some(_) => 2,
    }
}

/// Every line end as one, without the last.
fn lines(text: &str) -> String {
    let mut text = if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_owned()
    };
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

impl TextFile {
    /// `None` when the contents are not text.
    pub fn open(mut file: Box<dyn Bytes>) -> io::Result<Option<Self>> {
        let size = file.seek(SeekFrom::End(0))?;
        let mut opened = Self {
            file,
            size,
            start: 0,
            encoding: None,
        };
        let mut sample = opened.bytes(0, LOOK)?;
        if let Some((encoding, mark)) = Encoding::for_bom(&sample) {
            opened.encoding = Some(encoding);
            opened.start = mark as u64;
            let (text, _) = encoding.decode_without_bom_handling(&sample[mark..]);
            return Ok(reads_as_text(&text).then_some(opened));
        }
        // Without one there is no zero in text: most other files end here.
        if sample.contains(&0) {
            return Ok(None);
        }
        let cut = size > LOOK_FURTHER;
        sample.extend(opened.bytes(LOOK, LOOK_FURTHER)?);
        opened.encoding = encoding_of(&sample, cut);
        let look = &sample[..sample.len().min(LOOK as usize)];
        let encoding = opened.encoding.unwrap_or(UTF_8);
        let (text, _) = encoding.decode_without_bom_handling(look);
        Ok(reads_as_text(&text).then_some(opened))
    }

    pub fn parts(&self) -> u32 {
        if self.size <= self.start {
            return 0;
        }
        u32::try_from(self.size.div_ceil(PART)).unwrap_or(u32::MAX)
    }

    /// What there is between two places; less when the file became shorter.
    fn bytes(&mut self, from: u64, to: u64) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let to = to.min(self.size);
        if from < to {
            self.file.seek(SeekFrom::Start(from))?;
            self.file.by_ref().take(to - from).read_to_end(&mut bytes)?;
        }
        Ok(bytes)
    }

    /// Where a part begins.
    fn edge(&mut self, part: u32) -> io::Result<u64> {
        if part == 0 {
            return Ok(self.start);
        }
        let place = u64::from(part) * PART;
        if place >= self.size {
            return Ok(self.size);
        }
        let wide = is_wide(self.encoding);
        let unit: u64 = if wide { 2 } else { 1 };
        // The line may have ended just before.
        let bytes = self.bytes(place - unit, place - unit + PART)?;
        let end = if wide {
            let line: [u8; 2] = if self.encoding == Some(UTF_16LE) {
                [b'\n', 0]
            } else {
                [0, b'\n']
            };
            bytes.as_chunks::<2>().0.iter().position(|c| *c == line)
        } else {
            bytes.iter().position(|b| *b == b'\n')
        };
        if let Some(at) = end {
            return Ok(place - unit + (at as u64 + 1) * unit);
        }
        // One long line: cut between two letters.
        // Nothing: the file became shorter.
        let here = bytes.get(unit as usize..).unwrap_or_default();
        let inside = if wide {
            let high = usize::from(self.encoding == Some(UTF_16LE));
            let second = here.get(high).is_some_and(|b| (0xDC..0xE0).contains(b));
            u64::from(second) * 2
        } else if self.encoding.is_none_or(|e| e == UTF_8) {
            here.iter()
                .take(3)
                .take_while(|b| **b & 0xC0 == 0x80)
                .count() as u64
        } else {
            self.inside_letter(place)?
        };
        Ok((place + inside).min(self.size))
    }

    /// How many bytes after `place` the letter it lies in ends; 0 between
    /// two letters. In the older East Asian encodings a byte does not tell:
    /// letters are counted from the last byte that can only stand alone.
    fn inside_letter(&mut self, place: u64) -> io::Result<u64> {
        let Some(encoding) = self.encoding.filter(|e| !e.is_single_byte()) else {
            return Ok(0);
        };
        for back in [4 * 1024, 64 * 1024, 1024 * 1024] {
            let from = place.saturating_sub(back).max(self.start);
            let bytes = self.bytes(from, place + 4)?;
            let here = ((place - from) as usize).min(bytes.len());
            let alone = bytes[..here].iter().rposition(|b| *b < 0x30);
            let mut at = match alone {
                Some(at) => at + 1,
                None if from == self.start || back == 1024 * 1024 => 0,
                None => continue,
            };
            while at < here {
                at += letter(encoding, &bytes[at..]);
            }
            return Ok((at - here) as u64);
        }
        Ok(0)
    }

    fn between(&mut self, from: u64, to: u64) -> io::Result<String> {
        let bytes = self.bytes(from, to)?;
        let encoding = self
            .encoding
            .or_else(|| encoding_of(&bytes, false))
            .unwrap_or(UTF_8);
        Ok(lines(&encoding.decode_without_bom_handling(&bytes).0))
    }

    pub fn part(&mut self, part: u32) -> io::Result<String> {
        let from = self.edge(part)?;
        let to = self.edge(part.saturating_add(1))?;
        self.between(from, to)
    }

    pub fn whole(&mut self) -> io::Result<String> {
        self.between(self.start, self.size)
    }
}

/// Serves one text file until no more is asked.
pub fn run(file: Box<dyn Bytes>, asks: &Asks, ending: &str) -> Result<(), String> {
    let not_read = |_| NOT_READ.to_owned();
    let Some(mut text) = TextFile::open(file).map_err(not_read)? else {
        tell(&Told::NotText, &[]);
        return Ok(());
    };
    let fits = text.size <= MAX_WHOLE_TEXT as u64;
    let told = Told::Text {
        parts: text.parts(),
        markdown: fits && matches!(ending, "md" | "markdown"),
    };
    tell(&told, &[]);
    while let Ok((ask, _)) = asks.recv() {
        match ask {
            Ask::Text { part } => {
                let read = text.part(part).map_err(not_read)?;
                tell(&Told::TextPart { part }, read.as_bytes());
            }
            Ask::WholeText => {
                let whole = if fits {
                    text.whole().map_err(not_read)?
                } else {
                    String::new()
                };
                if fits && whole.len() <= MAX_WHOLE_TEXT {
                    tell(&Told::WholeText, whole.as_bytes());
                } else {
                    let read = text.part(0).map_err(not_read)?;
                    tell(&Told::TextPart { part: 0 }, read.as_bytes());
                }
            }
            Ask::Find { terms, .. } => {
                let mut found = Vec::new();
                for part in 0..text.parts().min(PARTS_SEARCHED) {
                    if !places(&text.part(part).map_err(not_read)?, &terms).is_empty() {
                        found.push(part);
                        break;
                    }
                }
                let told = Told::Found {
                    found,
                    scans: Vec::new(),
                    done: true,
                };
                tell(&told, &[]);
            }
            Ask::Markdown if fits => {
                let blocks = markdown::blocks(&text.whole().map_err(not_read)?);
                if blocks.fits() {
                    tell(&Told::Markdown, &pack(&blocks));
                } else {
                    // Too many blocks: its source is shown.
                    let parts = text.parts();
                    let markdown = false;
                    tell(&Told::Text { parts, markdown }, &[]);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn open(bytes: &[u8]) -> Option<TextFile> {
        TextFile::open(Box::new(Cursor::new(bytes.to_vec()))).unwrap()
    }

    fn whole(bytes: &[u8]) -> String {
        open(bytes).unwrap().whole().unwrap()
    }

    fn all_parts(bytes: &[u8]) -> Vec<String> {
        let mut file = open(bytes).unwrap();
        (0..file.parts()).map(|p| file.part(p).unwrap()).collect()
    }

    #[test]
    fn central_european_and_cyrillic_read_the_same_in_every_encoding() {
        let text = "Faktura za elektřinu: Jiří Dvořák, Žižkova ulice 5, zaplaceno v únoru.\n\
                    Tuto fakturu uschovejte ještě pět let.";
        assert_eq!(whole(text.as_bytes()), text);
        assert_eq!(whole(format!("\u{feff}{text}").as_bytes()), text);
        let (old, _, _) = encoding_rs::WINDOWS_1250.encode(text);
        assert_eq!(whole(&old), text);
        for little in [true, false] {
            let mut bytes = Vec::new();
            for unit in format!("\u{feff}{text}").encode_utf16() {
                bytes.extend(if little {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                });
            }
            assert_eq!(whole(&bytes), text);
        }
        let text = "Рачун за струју је плаћен у фебруару ове године.";
        let (old, _, _) = encoding_rs::WINDOWS_1251.encode(text);
        assert_eq!(whole(&old), text);
    }

    #[test]
    fn other_contents_are_not_text() {
        assert!(open(b"MZ\x90\x00\x03\x00").is_none());
        assert!(open(&[0xFF, 0xFE, 0x01, 0x00, 0x02, 0x00, 0x03]).is_none());
        let noise: Vec<u8> = (0..4000u32)
            .map(|n| (n * n * 7 + n / 3) as u8 | 1)
            .collect();
        assert!(open(&noise).is_none());
        assert_eq!(open(b"").unwrap().parts(), 0);
        assert_eq!(open(b"\xEF\xBB\xBF").unwrap().parts(), 0);
        assert!(open(b"\x1b[31mred\x1b[0m\n").is_some(), "a log in color");
    }

    #[test]
    fn the_parts_are_the_whole_cut_between_lines() {
        let mut text = String::new();
        let mut n = 0;
        while text.len() < 300_000 {
            text += &format!("row {n}: {}\r\n", "č".repeat(n % 200));
            n += 1;
        }
        let parts = all_parts(text.as_bytes());
        assert_eq!(parts.len(), text.len().div_ceil(PART as usize));
        assert!(parts.iter().all(|p| p.starts_with("row ")));
        assert_eq!(parts.join("\n"), text.replace("\r\n", "\n").trim_end());
        let wide: Vec<u8> = format!("\u{feff}{text}")
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        let parts = all_parts(&wide);
        assert!(parts.len() > 5);
        assert_eq!(parts.join("\n"), text.replace("\r\n", "\n").trim_end());
    }

    #[test]
    fn a_line_without_end_is_cut_between_letters() {
        for text in ["č".repeat(100_000), format!("a{}", "č".repeat(100_000))] {
            assert_eq!(all_parts(text.as_bytes()).concat(), text);
        }
        let text = format!("\u{feff}a{}", "😀".repeat(50_000));
        let wide: Vec<u8> = text.encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(all_parts(&wide).concat(), text[3..]);
    }

    #[test]
    fn older_east_asian_text_is_cut_between_letters() {
        use encoding_rs::{BIG5, EUC_KR};
        let japanese = "吾輩は猫である。名前はまだ無い。ﾈｺどこで生れたかとんと見当がつかぬ。";
        let chinese = "天地玄黄，宇宙洪荒。日月盈昃，辰宿列张。";
        let old_chinese = "天地玄黃，宇宙洪荒。日月盈昃，辰宿列張。";
        let korean = "모든 국민은 인간으로서의 존엄과 가치를 가지며 행복을 추구할 권리를 가진다。";
        for (encoding, line) in [
            (SHIFT_JIS, japanese),
            (EUC_JP, japanese),
            (GBK, chinese),
            (GB18030, "天地玄黄㐀宇宙洪荒"),
            (BIG5, old_chinese),
            (EUC_KR, korean),
        ] {
            for before in ["", "a", "ab "] {
                let text = format!("{before}{}", line.repeat(6000));
                let (bytes, _, lost) = encoding.encode(&text);
                assert!(!lost, "{}", encoding.name());
                let mut file = TextFile {
                    size: bytes.len() as u64,
                    file: Box::new(Cursor::new(bytes.into_owned())),
                    start: 0,
                    encoding: Some(encoding),
                };
                assert!(file.parts() > 2);
                let parts: Vec<_> = (0..file.parts()).map(|p| file.part(p).unwrap()).collect();
                assert!(
                    parts.concat() == text,
                    "{} after {before:?}",
                    encoding.name()
                );
            }
        }
    }

    /// A file that others make shorter while it is open.
    struct Shrinking(std::sync::Arc<std::sync::Mutex<Vec<u8>>>, u64);

    impl Read for Shrinking {
        fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
            let bytes = self.0.lock().unwrap();
            let left = bytes.get(self.1 as usize..).unwrap_or_default();
            let n = left.len().min(to.len());
            to[..n].copy_from_slice(&left[..n]);
            self.1 += n as u64;
            Ok(n)
        }
    }

    impl io::Seek for Shrinking {
        fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
            self.1 = match to {
                SeekFrom::Start(at) => at,
                SeekFrom::End(_) => self.0.lock().unwrap().len() as u64,
                SeekFrom::Current(_) => self.1,
            };
            Ok(self.1)
        }
    }

    #[test]
    fn a_file_that_became_shorter_has_empty_parts_at_its_end() {
        for wide in [false, true] {
            let mut bytes = "a line\n".repeat(50_000).into_bytes();
            if wide {
                bytes = bytes.iter().flat_map(|b| [*b, 0]).collect();
                bytes.splice(0..0, [0xFF, 0xFE]);
            }
            let shared = std::sync::Arc::new(std::sync::Mutex::new(bytes));
            let file = Shrinking(shared.clone(), 0);
            let mut file = TextFile::open(Box::new(file)).unwrap().unwrap();
            shared.lock().unwrap().truncate(100);
            assert_eq!(file.part(file.parts() - 1).unwrap(), "");
            assert!(file.part(0).unwrap().starts_with("a line\na"));
        }
    }

    #[test]
    fn letters_far_into_plain_text_are_still_read() {
        let text = format!(
            "{}Žlutá loďka pluje po řece.\n",
            "plain line\n".repeat(200_000)
        );
        let (old, _, _) = encoding_rs::WINDOWS_1250.encode(&text);
        let last = all_parts(&old).pop().unwrap();
        assert!(last.ends_with("Žlutá loďka pluje po řece."), "{last:?}");
    }
}
