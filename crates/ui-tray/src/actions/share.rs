//! Share paths: the selected rows' paths or names as text, for the
//! clipboard or a file. Each entry uses every selected row, offline ones
//! too: it needs only the path.

use std::path::Path;

use core_protocol::message::ResultRow;

use super::custom::{Shell, quote};
use crate::format;

/// The line end of text files and the clipboard on this system.
pub const NEWLINE: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// The longest file name made from a search, before its ending.
const MAX_FILE_STEM: usize = 100;

/// A row's full path.
pub fn full_path(row: &ResultRow) -> String {
    Path::new(&row.folder).join(&row.name).display().to_string()
}

/// Copy paths and Save as TXT file: full paths, one per line.
pub fn paths(rows: &[ResultRow]) -> String {
    lines(rows.iter().map(full_path))
}

/// Copy names: names only, one per line.
pub fn names(rows: &[ResultRow]) -> String {
    lines(rows.iter().map(|r| r.name.clone()))
}

fn lines(items: impl Iterator<Item = String>) -> String {
    let mut out = String::new();
    for item in items {
        out.push_str(&item);
        out.push_str(NEWLINE);
    }
    out
}

/// Copy for command line: each path quoted the way this system's shell
/// needs, separated by spaces.
pub fn command_line(rows: &[ResultRow]) -> String {
    rows.iter()
        .map(|r| quote(&full_path(r), Shell::here()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Save as CSV file: the window's columns in their order (name, path,
/// size in bytes, date modified), UTF-8 with the byte order mark so that
/// spreadsheets read letters such as é. `offset` gives the time zone's
/// offset from UTC, in seconds, at a time.
pub fn csv(rows: &[ResultRow], offset: impl Fn(i64) -> i64) -> Vec<u8> {
    let mut text = String::from("\u{feff}Name,Path,Size (bytes),Date modified");
    text.push_str(NEWLINE);
    for r in rows {
        let size = if r.is_dir {
            String::new()
        } else {
            r.size.to_string()
        };
        let date = format::date(r.modified.0, offset(r.modified.0));
        let fields = [r.name.as_str(), &full_path(r), &size, &date].map(csv_field);
        text.push_str(&fields.join(","));
        text.push_str(NEWLINE);
    }
    text.into_bytes()
}

/// A field in double quotes when it holds a comma, a quote or a line end;
/// a quote inside doubled.
fn csv_field(field: &str) -> String {
    if field.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_owned()
    }
}

/// The file name the save dialog offers: the search text, the characters
/// a file name cannot hold replaced by `_`, at most 100 characters,
/// "results" when nothing is left; then `.ending`.
pub fn file_name(search: &str, ending: &str) -> String {
    let mut stem: String = search
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                '_'
            } else {
                c
            }
        })
        .take(MAX_FILE_STEM)
        .collect();
    // Windows drops dots and spaces at the end of a name.
    while stem.ends_with(['.', ' ']) {
        stem.pop();
    }
    if stem.trim_matches('_').is_empty() {
        stem = "results".into();
    }
    format!("{stem}.{ending}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_protocol::message::{RowOpen, Timestamp};

    fn row(folder: &str, name: &str) -> ResultRow {
        ResultRow {
            name: name.into(),
            folder: folder.into(),
            size: 1234,
            modified: Timestamp(0),
            created: Timestamp(0),
            is_dir: false,
            hidden: false,
            system: false,
            cut: false,
            offline: false,
            open: RowOpen::Own,
            line: None,
        }
    }

    fn sample() -> Vec<ResultRow> {
        if cfg!(windows) {
            vec![
                row(r"C:\Music", "Enya.mp3"),
                row(r"D:\Docs", "café, menu.txt"),
            ]
        } else {
            vec![row("/music", "Enya.mp3"), row("/docs", "café, menu.txt")]
        }
    }

    #[test]
    fn paths_and_names_one_per_line() {
        let rows = sample();
        let want = if cfg!(windows) {
            "C:\\Music\\Enya.mp3\r\nD:\\Docs\\café, menu.txt\r\n"
        } else {
            "/music/Enya.mp3\n/docs/café, menu.txt\n"
        };
        assert_eq!(paths(&rows), want);
        assert_eq!(
            names(&rows),
            format!("Enya.mp3{NEWLINE}café, menu.txt{NEWLINE}")
        );
    }

    #[test]
    fn command_line_quotes_each_path() {
        let want = if cfg!(windows) {
            r#""C:\Music\Enya.mp3" "D:\Docs\café, menu.txt""#
        } else {
            "'/music/Enya.mp3' '/docs/café, menu.txt'"
        };
        assert_eq!(command_line(&sample()), want);
        assert_eq!(quote("it's", Shell::Sh), r"'it'\''s'");
        assert_eq!(quote(r"C:\a b", Shell::Cmd), r#""C:\a b""#);
    }

    #[test]
    fn csv_has_the_byte_order_mark_and_keeps_letters() {
        let mut rows = sample();
        rows[1].modified = Timestamp(1_773_479_520);
        let mut folder = rows[0].clone();
        folder.is_dir = true;
        folder.name = "say \"hi\"".into();
        rows.push(folder);
        let bytes = csv(&rows, |_| 0);
        assert_eq!(&bytes[..3], [0xEF, 0xBB, 0xBF]);
        let text = String::from_utf8(bytes).unwrap();
        let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
        assert_eq!(lines[0], "Name,Path,Size (bytes),Date modified");
        assert!(lines[1].starts_with("Enya.mp3,"), "{}", lines[1]);
        assert!(lines[1].ends_with(",1234,"), "{}", lines[1]);
        assert!(
            lines[2].starts_with("\"café, menu.txt\",\""),
            "{}",
            lines[2]
        );
        assert!(
            lines[2].ends_with(&format!(",1234,{}", format::date(1_773_479_520, 0))),
            "{}",
            lines[2]
        );
        // A folder has no size; a quote inside is doubled.
        assert!(lines[3].starts_with("\"say \"\"hi\"\"\","), "{}", lines[3]);
        assert!(lines[3].ends_with(",,"), "{}", lines[3]);
    }

    #[test]
    fn file_name_from_the_search() {
        assert_eq!(file_name("music enya", "csv"), "music enya.csv");
        assert_eq!(
            file_name(r#"ext:mp3 "a/b" c?"#, "txt"),
            "ext_mp3 _a_b_ c_.txt"
        );
        assert_eq!(file_name("  ", "txt"), "results.txt");
        assert_eq!(file_name("***", "txt"), "results.txt");
        assert_eq!(file_name("end.", "txt"), "end.txt");
        let long = "x".repeat(300);
        assert_eq!(file_name(&long, "csv").len(), 100 + 4);
    }
}
