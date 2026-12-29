//! Case folding for search: upper and lower case match each other, using
//! Unicode's lower-case mapping. This is not full Unicode case folding: for
//! example German sharp s does not match "ss", and Greek final sigma does
//! not match the other sigma.
//!
//! A letter with an accent is the same whether a name holds it as one
//! character or as the letter and the accent after it, as names made on a
//! Mac do.

use std::borrow::Cow;

/// `s` with every letter and its accent as one character, where there is
/// one.
pub fn composed(s: &str) -> Cow<'_, str> {
    // Up to U+02FF nothing is ever put together.
    if s.bytes().all(|b| b < 0xCC) {
        return Cow::Borrowed(s);
    }
    icu_normalizer::ComposingNormalizerBorrowed::new_nfc().normalize(s)
}

/// Appends the folded form of `s` to `out`.
pub fn fold_into(s: &str, out: &mut Vec<u8>) {
    if s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase()));
    } else {
        let mut buf = [0u8; 4];
        let start = out.len();
        for c in s.chars().flat_map(char::to_lowercase) {
            out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
        }
        let low = std::str::from_utf8(&out[start..]).expect("written from chars");
        if let Cow::Owned(one) = composed(low) {
            out.truncate(start);
            out.extend_from_slice(one.as_bytes());
        }
    }
}

/// Whether two names differ at most in upper and lower case. The two forms
/// of a letter with an accent are different here, as they are on a disk.
pub(crate) fn same_but_case(a: &str, b: &str) -> bool {
    let low = |s| str::chars(s).flat_map(char::to_lowercase);
    low(a).eq(low(b))
}

/// The folded form of `s`.
pub fn fold(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    fold_into(s, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_and_other_letters_fold() {
        assert_eq!(fold("Invoice.PDF"), b"invoice.pdf");
        // Latin with an accent, Greek, Cyrillic.
        assert_eq!(
            fold("\u{C9}T\u{C9} \u{C9}pi"),
            "\u{E9}t\u{E9} \u{E9}pi".as_bytes()
        );
        assert_eq!(
            fold("\u{391}\u{398}\u{397}"),
            "\u{3B1}\u{3B8}\u{3B7}".as_bytes()
        );
        assert_eq!(fold("\u{41C}\u{41E}"), "\u{43C}\u{43E}".as_bytes());
    }

    #[test]
    fn a_letter_and_its_accent_are_one_however_they_are_stored() {
        for (one, two) in [
            ("REÇU", "REC\u{327}U"),
            ("Ёлка", "Е\u{308}лка"),
            ("Άλφα", "Α\u{301}λφα"),
            ("ガ", "カ\u{3099}"),
            ("한글", "\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}"),
            ("ǰ", "J\u{30C}"),
            ("Việt", "Vie\u{323}\u{302}t"),
            ("İ", "I\u{307}"),
        ] {
            assert_eq!(fold(one), fold(two), "{one}");
            let folded = String::from_utf8(fold(two)).unwrap();
            assert_eq!(fold(&folded), folded.as_bytes(), "{one} stays as it is");
        }
        assert_ne!(fold("recu"), fold("reçu"));
        assert!(matches!(composed("Reçu"), Cow::Borrowed(_)));
        assert_eq!(composed("Rec\u{327}u"), "Reçu");
    }
}
