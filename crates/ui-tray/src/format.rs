//! Numbers, sizes and dates as the window shows them.

use core_protocol::sounds::MusicFacts;

/// 12345 as "12,345".
pub fn count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 entry", "2 entries".
pub fn plural(n: u64, one: &str, many: &str) -> String {
    format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// The length of a video or music, or a place in it: 2:05, 1:02:05.
pub fn length(milliseconds: u64) -> String {
    let seconds = milliseconds / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match hours {
        0 => format!("{minutes}:{seconds:02}"),
        _ => format!("{hours}:{minutes:02}:{seconds:02}"),
    }
}

/// What music says of itself, a line for each; what it does not is left out.
pub fn music(facts: &MusicFacts) -> Vec<String> {
    let texts = [
        ("Title", &facts.title),
        ("Artist", &facts.artist),
        ("Album", &facts.album),
        ("Year", &facts.year),
    ];
    let texts = texts.into_iter().filter(|(_, text)| !text.is_empty());
    let mut lines: Vec<String> = texts.map(|(what, text)| format!("{what} {text}")).collect();
    if facts.length > 0 {
        lines.push(format!("Length {}", length(facts.length)));
    }
    if !facts.format.is_empty() {
        lines.push(facts.format.clone());
    }
    lines
}

/// A file size as Windows Explorer shows it: units of 1024 bytes, named
/// KB, MB, GB and TB.
pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return plural(bytes, "byte", "bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{} {}", count(value.round() as u64), UNITS[unit])
    }
}

/// Seconds since 1970-01-01 00:00 UTC as local "2026-12-03 23:45".
/// `utc_offset`: seconds to add to UTC for local time at that moment, from
/// `localtime::Zone::offset_at` for the same time. A time of 0 (not
/// known) shows nothing.
pub fn date(utc: i64, utc_offset: i64) -> String {
    if utc == 0 {
        return String::new();
    }
    let local = utc + utc_offset;
    let (y, m, d) = civil_from_days(local.div_euclid(86_400));
    let minutes = local.rem_euclid(86_400) / 60;
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        minutes / 60,
        minutes % 60
    )
}

/// Year, month, day of a day counted from 1970-01-01 (Howard Hinnant's
/// "civil_from_days" method).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        assert_eq!(length(0), "0:00");
        assert_eq!(length(125_900), "2:05");
        assert_eq!(length(3_725_000), "1:02:05");
    }

    #[test]
    fn counts() {
        assert_eq!(count(0), "0");
        assert_eq!(count(999), "999");
        assert_eq!(count(1000), "1,000");
        assert_eq!(count(1_234_567), "1,234,567");
        assert_eq!(plural(1, "entry", "entries"), "1 entry");
        assert_eq!(plural(2_000, "entry", "entries"), "2,000 entries");
    }

    #[test]
    fn sizes() {
        assert_eq!(size(1), "1 byte");
        assert_eq!(size(1023), "1,023 bytes");
        assert_eq!(size(1024), "1.0 KB");
        assert_eq!(size(5000), "4.9 KB");
        assert_eq!(size(200 * 1024), "200 KB");
        assert_eq!(size(3 << 30), "3.0 GB");
        assert_eq!(size(5000 << 40), "5,000 TB");
    }

    #[test]
    fn music_leaves_out_what_the_file_does_not_say() {
        let mut facts = MusicFacts {
            length: 125_000,
            artist: "Anna".into(),
            format: "MP3, 320 kb/s".into(),
            ..MusicFacts::default()
        };
        assert_eq!(
            music(&facts),
            ["Artist Anna", "Length 2:05", "MP3, 320 kb/s"]
        );
        facts = MusicFacts::default();
        assert!(music(&facts).is_empty());
    }

    #[test]
    fn dates() {
        // 2026-12-02 00:00 UTC, the same value query-engine's tests use.
        let day = 1_796_169_600;
        assert_eq!(date(day, 0), "2026-12-02 00:00");
        assert_eq!(date(day + 23 * 3600 + 45 * 60, 0), "2026-12-02 23:45");
        // One hour east of UTC: already the next day.
        assert_eq!(date(day + 23 * 3600 + 45 * 60, 3600), "2026-12-03 00:45");
        assert_eq!(date(day, -3600), "2026-12-01 23:00");
        assert_eq!(date(951_782_400, 0), "2000-02-29 00:00");
        assert_eq!(date(0, 3600), "");
    }
}
