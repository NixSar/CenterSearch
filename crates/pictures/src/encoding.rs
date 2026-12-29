//! The encoding of a text file, told by its contents.

use chardetng::{EncodingDetector, Iso2022JpDetection, Utf8Detection};
use encoding_rs::{Encoding, UTF_8};

/// The encoding of text without a byte order mark; `None` when it is plain
/// ASCII. `cut`: the bytes end anywhere, also inside a letter.
pub fn encoding_of(bytes: &[u8], cut: bool) -> Option<&'static Encoding> {
    if bytes.is_ascii() {
        return None;
    }
    let utf8 = match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(e) if cut && e.error_len().is_none() => true,
        Err(_) => {
            // Damaged in a few places it still is what most of it says.
            let text = String::from_utf8_lossy(bytes);
            let letters = text.chars().filter(|c| !c.is_ascii());
            let (bad, all) = letters.fold((0usize, 0usize), |(bad, all), c| {
                (bad + usize::from(c == char::REPLACEMENT_CHARACTER), all + 1)
            });
            bad * 10 <= all
        }
    };
    if utf8 {
        return Some(UTF_8);
    }
    let mut detector = EncodingDetector::new(Iso2022JpDetection::Deny);
    detector.feed(bytes, true);
    Some(detector.guess(None, Utf8Detection::Deny))
}

/// Whether the decoded start of a file reads as text.
pub fn reads_as_text(text: &str) -> bool {
    let (mut bad, mut all) = (0usize, 0usize);
    for c in text.chars() {
        if c == '\0' {
            return false;
        }
        let fine = matches!(c, '\t' | '\n' | '\r' | '\x0c' | '\x08' | '\x1b');
        bad += usize::from((c.is_control() && !fine) || c == char::REPLACEMENT_CHARACTER);
        all += 1;
    }
    bad * 100 <= all
}

/// The first bytes tell whether a file is text, up to `LOOK_FURTHER`
/// its encoding.
const LOOK: usize = 64 * 1024;
const LOOK_FURTHER: usize = 1024 * 1024;

/// The text of a file, or `None` when its contents are not text. `cut`: the
/// file goes on after these bytes.
pub fn decode(bytes: &[u8], cut: bool) -> Option<String> {
    let look = &bytes[..bytes.len().min(LOOK)];
    let (encoding, bytes, look) = match Encoding::for_bom(look) {
        Some((encoding, mark)) => (encoding, &bytes[mark..], &look[mark..]),
        // Without a mark there is no zero in text.
        None if look.contains(&0) => return None,
        None => {
            let further = &bytes[..bytes.len().min(LOOK_FURTHER)];
            let mut encoding = encoding_of(further, cut || further.len() < bytes.len());
            if encoding.is_none() {
                encoding = encoding_of(bytes, cut);
            }
            (encoding.unwrap_or(UTF_8), bytes, look)
        }
    };
    // It may end inside a letter.
    let start = encoding.decode_without_bom_handling(look).0;
    let start = start
        .strip_suffix(char::REPLACEMENT_CHARACTER)
        .unwrap_or(&start);
    if !reads_as_text(start) {
        return None;
    }
    let mut text = encoding.decode_without_bom_handling(bytes).0.into_owned();
    if cut && text.ends_with(char::REPLACEMENT_CHARACTER) {
        text.pop();
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_reads_the_same_in_every_encoding() {
        let text = "Účet za elektřinu: Jiří Dvořák, Říční 5, zaplaceno v únoru.\n";
        assert_eq!(decode(text.as_bytes(), false).unwrap(), text);
        let (old, _, _) = encoding_rs::WINDOWS_1250.encode(text);
        assert_eq!(decode(&old, false).unwrap(), text);
        let marked = format!("\u{feff}{text}");
        assert_eq!(decode(marked.as_bytes(), false).unwrap(), text);
        let wide: Vec<u8> = marked.encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(decode(&wide, false).unwrap(), text);
        // The letters come late.
        let late = "plain line\n".repeat(120_000) + text;
        let (old, _, _) = encoding_rs::WINDOWS_1250.encode(&late);
        assert!(decode(&old, false).unwrap() == late);
    }

    #[test]
    fn a_letter_cut_at_the_end_is_left_out_and_other_contents_are_no_text() {
        let text = "Žižkova ulice, ž".as_bytes();
        assert_eq!(
            decode(&text[..text.len() - 1], true).unwrap(),
            "Žižkova ulice, "
        );
        assert_eq!(decode(b"", false).unwrap(), "");
        assert!(decode(b"MZ\x90\x00\x03\x00", false).is_none());
    }
}
