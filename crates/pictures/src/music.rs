//! What the preview pane shows of music: its cover, and what the file says
//! of it.

use core_protocol::sounds::{MAX_TAG, MusicFacts};
use image::RgbImage;
use pictures::decode::{Limits, MAX_SIDE, decode_within};

use crate::ffmpeg::{Film, Kept};

/// A cover is a small picture; a larger one is left out.
const COVER: Limits = Limits {
    side: MAX_SIDE,
    bytes: 1 << 30,
    white: true,
};

/// The first cover kept in the file; damaged ones are left out.
pub fn cover(film: &Film) -> Option<RgbImage> {
    let mut covers = film.covers().into_iter();
    covers.find_map(|cover| decode_within(&cover, "", &COVER).ok())
}

pub fn facts(film: &Film) -> MusicFacts {
    let first = |names: &[&std::ffi::CStr]| {
        let found = names.iter().filter_map(|name| film.tag(name));
        found
            .map(|text| cleaned(&text))
            .find(|text| !text.is_empty())
            .unwrap_or_default()
    };
    let date = first(&[c"date", c"year", c"date_released", c"date_recorded"]);
    MusicFacts {
        length: film.length,
        title: first(&[c"title"]),
        artist: first(&[c"artist", c"album_artist", c"author"]),
        album: first(&[c"album"]),
        year: year(&date),
        format: film.kept().map_or(String::new(), |kept| format(&kept)),
    }
}

/// In one line, and not longer than is told.
fn cleaned(text: &str) -> String {
    let words: Vec<&str> = text
        .split(|c: char| c.is_whitespace() || c.is_control())
        .filter(|word| !word.is_empty())
        .collect();
    words.join(" ").chars().take(MAX_TAG).collect()
}

/// The year of a date: its first four digits that stand together.
fn year(date: &str) -> String {
    let numbers = date.split(|c: char| !c.is_ascii_digit());
    let mut years = numbers.filter(|number| number.len() == 4 || number.len() == 8);
    years.next().map_or(String::new(), |n| n[..4].to_owned())
}

/// "MP3, 320 kb/s", or of sound that is kept whole "FLAC, 44.1 kHz, 16 bit".
fn format(kept: &Kept) -> String {
    let codec = kept.codec.as_str();
    let (name, whole) = match codec {
        "flac" | "alac" => (codec.to_uppercase(), true),
        "ape" => ("Monkey's Audio".into(), true),
        "wavpack" => ("WavPack".into(), true),
        "wmalossless" => ("WMA Lossless".into(), true),
        "opus" => ("Opus".into(), false),
        "vorbis" => ("Vorbis".into(), false),
        _ if codec.starts_with("pcm_") => ("PCM".into(), true),
        _ if codec.starts_with("wma") => ("WMA".into(), false),
        _ if codec.starts_with("mp3") => ("MP3".into(), false),
        _ => (codec.to_uppercase().replace('_', " "), false),
    };
    let mut parts = vec![name];
    if whole {
        if kept.rate > 0 {
            parts.push(format!("{} kHz", f64::from(kept.rate) / 1000.0));
        }
        if kept.bits > 0 {
            parts.push(format!("{} bit", kept.bits));
        }
    } else if kept.bit_rate >= 500 {
        parts.push(format!("{} kb/s", (kept.bit_rate + 500) / 1000));
    }
    parts.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags_are_told_in_one_line() {
        assert_eq!(cleaned("  a\r\n\tb\0c  "), "a b c");
        assert_eq!(cleaned(&"ž".repeat(1000)).chars().count(), MAX_TAG);
        assert_eq!(cleaned(" \n "), "");
    }

    #[test]
    fn the_year_of_a_date() {
        for (date, expected) in [
            ("1998", "1998"),
            ("1998-05-01T10:00:00", "1998"),
            ("01.05.1998", "1998"),
            ("19980501", "1998"),
            ("98", ""),
            ("", ""),
        ] {
            assert_eq!(year(date), expected, "{date}");
        }
    }

    #[test]
    fn the_format_as_people_know_it() {
        let format = |codec: &str, rate, bits, bit_rate| {
            let codec = codec.to_owned();
            format(&Kept {
                codec,
                rate,
                bits,
                bit_rate,
            })
        };
        assert_eq!(format("mp3", 44_100, 0, 320_000), "MP3, 320 kb/s");
        assert_eq!(format("flac", 44_100, 16, 0), "FLAC, 44.1 kHz, 16 bit");
        assert_eq!(format("pcm_s24le", 96_000, 24, 0), "PCM, 96 kHz, 24 bit");
        assert_eq!(format("wmav2", 44_100, 0, 0), "WMA");
    }
}
