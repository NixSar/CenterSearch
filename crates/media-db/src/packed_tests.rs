use super::*;
use crate::search::{composed, fold_text};

fn record(text: &str, lines: &[&str]) -> TextRecord {
    let line = |(n, text): (usize, &&str)| Line {
        x: 0.125,
        y: n as f32 / 100.0,
        width: 1.0,
        height: 0.0,
        text: (*text).into(),
    };
    TextRecord {
        model: "ocr-1".into(),
        text: text.into(),
        boxes: lines.iter().enumerate().map(line).collect(),
    }
}

/// Packed and unpacked; gives what is kept beside the copy.
fn there_and_back(record: &TextRecord) -> Kept {
    let (copy, kept) = pack(record);
    assert_eq!(copy, fold_text(&record.text));
    let back = unpack(&copy, kept.clone()).unwrap();
    assert_eq!((&back.model, &back.text), (&record.model, &record.text));
    assert_eq!(back.boxes.len(), record.boxes.len());
    for (a, b) in back.boxes.iter().zip(&record.boxes) {
        assert_eq!(a.text, b.text);
        for (a, b) in [
            (a.x, b.x),
            (a.y, b.y),
            (a.width, b.width),
            (a.height, b.height),
        ] {
            assert!((a - b).abs() < 1.0 / 65_000.0, "{a} {b}");
        }
    }
    kept
}

#[test]
fn a_text_comes_back_as_it_was_read() {
    for text in [
        "",
        " ",
        "plain words",
        "Invoice No. 2048\nTotal: 12 EUR",
        "  Leading and trailing \r\n\r\n\t spaces  ",
        "a \n b\n\n\nc",
        "Reçu no. 2048\nde FÉVRIER",
        "Ärger im BÜRO, straße",
        "İstanbul Iğdır",
        "ΟΔΟΣ Άλφα",
        "Счёт Ёлка",
        "حساب 中文发票 한국어 ガイド हिन्दी",
        "x\u{30C}y \u{300} \u{300}",
        "nbsp\u{A0}and\u{2003}wide",
        "😀 Smile 😀",
        "ﬁ Ǆ ŉ",
    ] {
        let text = composed(text).into_owned();
        assert_eq!(there_and_back(&record(&text, &[])).whole, None, "{text:?}");
    }
}

#[test]
fn a_text_of_any_characters_comes_back() {
    let mut seed = 7u64;
    let mut next = |most: u64| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed % most
    };
    for _ in 0..3000 {
        let count = next(40);
        let text: String = (0..count)
            .filter_map(|_| match next(5) {
                0 => char::from_u32(next(0x250) as u32),
                1 => char::from_u32(0x300 + next(0x200) as u32),
                2 => Some(['\n', '\r', ' ', '\t', '\u{A0}'][next(5) as usize]),
                3 => char::from_u32(next(0x3_0000) as u32),
                _ => Some(char::from(b'a' + next(26) as u8)),
            })
            .collect();
        there_and_back(&record(&composed(&text), &[]));
    }
}

#[test]
fn lines_of_the_text_are_not_kept_again() {
    let text = "Invoice 2048\nTotal\n\nTotal due";
    let kept = there_and_back(&record(text, &["Invoice 2048", "Total", "Total due"]));
    assert_eq!(kept.lines, None);
    assert_eq!(kept.spans, [0, 0, 0, 0, 0, 0]);
    // Parts of a line, cut or with something between.
    let kept = there_and_back(&record("one two three four", &["one", "three fo"]));
    assert_eq!(kept.lines, None);
    // In another order, or not in the text: they are kept.
    assert!(there_and_back(&record("b\na", &["a", "b"])).lines.is_some());
    assert!(there_and_back(&record("text", &["other"])).lines.is_some());
    there_and_back(&record("text", &["", "text"]));
    there_and_back(&record("", &["", ""]));
}

#[test]
fn a_copy_of_another_text_is_refused() {
    let (_, kept) = pack(&record("Hello World", &[]));
    assert_eq!(unpack("hello", kept.clone()), None);
    assert_eq!(unpack("", kept.clone()), None);
    assert_eq!(unpack("hello world and more", kept), None);
}
