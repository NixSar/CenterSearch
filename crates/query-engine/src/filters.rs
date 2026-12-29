//! The list of filters.
//!
//! Every filter is one row of [`FILTERS`].
//!
//! - Adding a filter whose kind of value already exists: one row here, one
//!   line in `docs/search.md`, one case in `tests/query_engine.rs`. The
//!   tests fail until all three are there.
//! - Removing a filter: delete the same three. When it was the last filter
//!   of its kind of value, the compiler then names that kind's unused
//!   pieces ([`Kind`], its arm in [`build`], its [`Test`] and the test's
//!   arm in `search.rs`), which go too.
//! - A new kind of value: one [`Kind`], its arms in [`build`] and
//!   [`Filter::needs`], and usually one [`Test`] with its arms in
//!   `Test::needs_path` and `search.rs`.
//! - Changing an extension group: its list here and its line in
//!   `docs/search.md`; a test compares the two.

use index_store::fold::{composed, fold};
use regex::RegexBuilder;

use crate::parse::{Clock, SEP, Test, TextTerm, path_text, plain};

/// Longest regular expression accepted once compiled, in bytes: keeps a
/// hostile pattern cheap.
const REGEX_SIZE_LIMIT: usize = 1 << 20;

/// What a filter needs from the index to test an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Needs {
    /// The entry alone: name, size, dates, attributes.
    Entry,
    /// The entry's full path, which the index builds only for entries that
    /// passed every other test.
    FullPath,
    /// The full path only when the text after the colon holds `\` or `/`.
    FullPathWhenTyped,
}

/// The kind of value a filter takes, and so how it is read and tested.
#[derive(Debug)]
pub(crate) enum Kind {
    /// Files whose extension is in the list. Text after the colon is also
    /// searched for, as with `file:`.
    Group(&'static [&'static str]),
    /// Extensions after the colon, `;` between them.
    Extensions,
    Size,
    Modified,
    Created,
    /// Attribute letters, all of which must be set.
    Attributes,
    /// Files only; text after the colon is also searched for.
    Files,
    /// Folders only; text after the colon is also searched for.
    Folders,
    /// Text looked for in what was read from a file, not in its name.
    Content,
    OcrText,
    DocText,
    /// Text matched with upper and lower case as typed.
    Case,
    Regex,
    /// Text matched against the full path instead of the name.
    Path,
    /// Entries directly in the folder.
    Parent,
    /// Entries anywhere below the folder.
    Below,
}

/// One filter.
#[derive(Debug)]
pub struct Filter {
    /// The part before the colon, in lower case. Typed in any case.
    pub keyword: &'static str,
    pub(crate) kind: Kind,
    /// One line of help.
    pub help: &'static str,
    /// A search term that uses it.
    pub example: &'static str,
}

impl Filter {
    /// What it needs from the index, worked out from its kind of value.
    pub fn needs(&self) -> Needs {
        match self.kind {
            Kind::Group(_) | Kind::Files | Kind::Folders | Kind::Case => Needs::FullPathWhenTyped,
            Kind::Path | Kind::Parent | Kind::Content | Kind::OcrText | Kind::DocText => {
                Needs::FullPath
            }
            Kind::Below
            | Kind::Extensions
            | Kind::Size
            | Kind::Modified
            | Kind::Created
            | Kind::Attributes
            | Kind::Regex => Needs::Entry,
        }
    }

    /// The extensions of an extension group; `None` for other filters.
    pub fn extensions(&self) -> Option<&'static [&'static str]> {
        match self.kind {
            Kind::Group(list) => Some(list),
            _ => None,
        }
    }
}

const AUDIO: &[&str] = &[
    "mp3", "flac", "wav", "aac", "m4a", "ogg", "opus", "wma", "aiff", "ape", "aif", "m4b", "mka",
    "wv", "mid", "midi", "mp2",
];
const VIDEO: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "mpg", "mpeg", "flv", "3gp", "ts", "mts",
    "m2ts", "vob", "ogv", "3g2", "mpe", "qt",
];
const PHOTO: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "tif", "tiff", "webp", "heic", "heif", "dng", "cr2", "cr3",
    "nef", "arw", "orf", "rw2", "avif", "raf", "pef", "srw", "jxl", "jfif", "svg", "ico", "psd",
    "jpe",
];
const DOC: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "txt", "md", "xls", "xlsx", "ods", "ppt", "pptx", "odp",
    "epub", "csv", "markdown", "docm", "xlsm", "pptm", "dot", "pps",
];
const ZIP: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "bz2", "xz", "zst", "cab", "iso", "tgz", "tbz2", "txz", "zipx",
];
const EXE: &[&str] = &[
    "exe", "msi", "bat", "cmd", "ps1", "com", "msix", "vbs", "sh", "appimage", "run", "deb", "rpm",
];

/// Every filter, in the order the help lists them.
pub static FILTERS: &[Filter] = &[
    Filter {
        keyword: "audio",
        kind: Kind::Group(AUDIO),
        help: "audio files (mp3, flac, wav, ...)",
        example: "audio:",
    },
    Filter {
        keyword: "video",
        kind: Kind::Group(VIDEO),
        help: "video files (mp4, mkv, avi, ...)",
        example: "video:",
    },
    Filter {
        keyword: "photo",
        kind: Kind::Group(PHOTO),
        help: "photos and pictures (jpg, png, heic, camera raw, ...)",
        example: "photo:holiday",
    },
    Filter {
        keyword: "doc",
        kind: Kind::Group(DOC),
        help: "documents (pdf, docx, odt, txt, xlsx, ...)",
        example: "doc:",
    },
    Filter {
        keyword: "zip",
        kind: Kind::Group(ZIP),
        help: "archives (zip, 7z, rar, tar, ...)",
        example: "zip:",
    },
    Filter {
        keyword: "exe",
        kind: Kind::Group(EXE),
        help: "programs and scripts (exe, msi, bat, ...)",
        example: "exe:",
    },
    Filter {
        keyword: "ext",
        kind: Kind::Extensions,
        help: "files with these extensions, ; between them",
        example: "ext:pdf;docx",
    },
    Filter {
        keyword: "size",
        kind: Kind::Size,
        help: "files by size: >10mb, <=1kb, 1mb..5mb, 5mb",
        example: "size:>10mb",
    },
    Filter {
        keyword: "dm",
        kind: Kind::Modified,
        help: "by date modified: today, 2026-11, march, monday, 7days, ranges with ..",
        example: "dm:7days",
    },
    Filter {
        keyword: "dc",
        kind: Kind::Created,
        help: "by date created, same values as dm:",
        example: "dc:2025",
    },
    Filter {
        keyword: "attrib",
        kind: Kind::Attributes,
        help: "by attributes, all letters must be set: d folder, h hidden, s system",
        example: "attrib:h",
    },
    Filter {
        keyword: "file",
        kind: Kind::Files,
        help: "files only; text after the colon is also searched for",
        example: "file:report",
    },
    Filter {
        keyword: "folder",
        kind: Kind::Folders,
        help: "folders only; text after the colon is also searched for",
        example: "folder:photos",
    },
    Filter {
        keyword: "content",
        kind: Kind::Content,
        help: "only the text inside files, not names",
        example: "content:invoice",
    },
    Filter {
        keyword: "ocrtext",
        kind: Kind::OcrText,
        help: "only the text read by OCR from images and PDFs, not names",
        example: "ocrtext:invoice",
    },
    Filter {
        keyword: "doctext",
        kind: Kind::DocText,
        help: "only the text in documents, not names and not images",
        example: "doctext:invoice",
    },
    Filter {
        keyword: "case",
        kind: Kind::Case,
        help: "text matched with upper and lower case as typed",
        example: "case:README",
    },
    Filter {
        keyword: "regex",
        kind: Kind::Regex,
        help: "name matched by a regular expression",
        example: r"regex:^tax_\d+\.pdf$",
    },
    Filter {
        keyword: "path",
        kind: Kind::Path,
        help: "text matched against the full path instead of the name",
        example: "path:invoices",
    },
    Filter {
        keyword: "parent",
        kind: Kind::Parent,
        help: "entries directly in this folder (their parent path is its full path)",
        example: r#"parent:"C:\tax""#,
    },
    Filter {
        keyword: "in",
        kind: Kind::Below,
        help: "entries anywhere below this folder",
        example: r#"in:"C:\tax""#,
    },
];

/// The filter with this keyword, typed in any case.
pub(crate) fn find(keyword: &str) -> Option<&'static Filter> {
    FILTERS
        .iter()
        .find(|f| f.keyword.eq_ignore_ascii_case(keyword))
}

/// The test for `filter` with `value`, the text after the colon. `quoted`
/// when any of it was in quotes.
pub(crate) fn build(
    filter: &Filter,
    value: &str,
    quoted: bool,
    clock: &Clock,
) -> Result<Test, String> {
    let k = filter.keyword;
    // `file:word` and the like: the filter plus that text.
    let with_text = |t: Test| {
        if value.is_empty() {
            t
        } else {
            Test::Both(Box::new(t), Box::new(plain(value, quoted, false, false)))
        }
    };
    Ok(match filter.kind {
        Kind::Group(list) => with_text(Test::Ext(list.iter().map(|e| (*e).to_owned()).collect())),
        Kind::Extensions => {
            let list: Vec<String> = value
                .split(';')
                .map(|e| e.trim().trim_start_matches('.'))
                .filter(|e| !e.is_empty())
                .map(|e| String::from_utf8_lossy(&fold(e)).into_owned())
                .collect();
            if list.is_empty() {
                return Err(format!("{k}: needs an extension, such as {k}:pdf"));
            }
            // Windows names cannot hold `*` or `?`; Linux names can.
            if cfg!(windows) && list.iter().any(|e| e.contains(['*', '?'])) {
                return Err(format!("{k}: takes no * or ?"));
            }
            if list.iter().any(|e| e.contains('.')) {
                return Err(format!(
                    "an extension is the part after the last dot, such as {k}:gz"
                ));
            }
            Test::Ext(list)
        }
        Kind::Size => {
            let (lo, hi) = crate::size::parse(value).map_err(str::to_owned)?;
            Test::Size(lo, hi)
        }
        Kind::Modified | Kind::Created => {
            let (lo, hi) = crate::dates::parse(value, clock).map_err(str::to_owned)?;
            if matches!(filter.kind, Kind::Modified) {
                Test::Modified(lo, hi)
            } else {
                Test::Created(lo, hi)
            }
        }
        Kind::Attributes => attributes(k, value)?,
        Kind::Files => with_text(Test::Files),
        Kind::Folders => with_text(Test::Folders),
        Kind::Content | Kind::OcrText | Kind::DocText => {
            if !quoted && value.contains(['*', '?']) {
                return Err(format!("{k}: takes no * or ?"));
            }
            Test::Inside(TextTerm {
                text: value.to_owned(),
                quoted,
                case: false,
                negate: false,
                ocr: matches!(filter.kind, Kind::OcrText),
                document: matches!(filter.kind, Kind::DocText),
            })
        }
        Kind::Case => {
            if value.is_empty() {
                return Err(format!("{k}: needs text after it, such as {k}:Report"));
            }
            plain(value, quoted, true, false)
        }
        Kind::Regex => {
            if value.is_empty() {
                return Err(format!("{k}: needs a regular expression after it"));
            }
            let r = RegexBuilder::new(&composed(value))
                .case_insensitive(true)
                .size_limit(REGEX_SIZE_LIMIT)
                .dfa_size_limit(REGEX_SIZE_LIMIT)
                .build()
                .map_err(|_| "this is not a valid regular expression".to_owned())?;
            Test::Regex(Box::new(r))
        }
        Kind::Path => {
            if value.is_empty() {
                return Err(format!("{k}: needs text after it, such as {k}:invoices"));
            }
            plain(value, quoted, false, true)
        }
        Kind::Parent => Test::Parent(folder(k, value)?),
        Kind::Below => Test::Below(folder(k, value)?),
    })
}

/// A folder's full path as a lower-case prefix ending in a separator.
fn folder(k: &str, value: &str) -> Result<Vec<u8>, String> {
    let typed = path_text(value);
    if typed.is_empty() {
        return Err(format!("{k}: needs a folder"));
    }
    if cfg!(windows) && typed.contains(['*', '?']) {
        return Err(format!("{k}: takes no * or ?"));
    }
    if !full_path(&typed) {
        return Err(format!(
            "{k}: needs a folder's full path, such as {}",
            if cfg!(windows) {
                r"C:\tax"
            } else {
                "/home/tax"
            }
        ));
    }
    let trimmed = typed.trim_end_matches(SEP);
    let mut f = fold(trimmed);
    f.push(SEP as u8);
    Ok(f)
}

/// Whether a path, in this system's form, starts at a drive's top: `C:` or
/// `\\server` on Windows, `/` elsewhere.
fn full_path(p: &str) -> bool {
    if cfg!(windows) {
        let b = p.as_bytes();
        let drive = b.len() >= 2
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b.len() == 2 || b[2] == b'\\');
        let share = b.len() > 2 && p.starts_with(r"\\") && b[2] != b'\\';
        drive || share
    } else {
        p.starts_with('/')
    }
}

/// `attrib:` letters. Only the attributes the index holds are accepted.
fn attributes(k: &str, value: &str) -> Result<Test, String> {
    if value.is_empty() {
        return Err(format!("{k}: needs letters, such as {k}:h"));
    }
    let (mut dir, mut hidden, mut system) = (false, false, false);
    for c in value.chars() {
        match c.to_ascii_lowercase() {
            'd' => dir = true,
            'h' => hidden = true,
            's' => system = true,
            // Letters Windows has, which the index does not hold.
            'a' | 'c' | 'e' | 'i' | 'l' | 'm' | 'n' | 'o' | 'p' | 'r' | 't' | 'u' | 'v' | 'x' => {
                return Err(format!(
                    "{k}: the index contains only d (folder), h (hidden) and s (system)"
                ));
            }
            _ => {
                return Err(format!(
                    "{k}: letters are d (folder), h (hidden) and s (system)"
                ));
            }
        }
    }
    Ok(Test::Attributes {
        dir,
        hidden,
        system,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse;

    fn one_hour_ahead(_: i64) -> i64 {
        3_600
    }

    const CLOCK: Clock = Clock {
        now: 1_796_223_600,
        offset_at: &one_hour_ahead,
    };

    #[test]
    fn keywords_are_unique_lower_case_and_letters() {
        for (i, f) in FILTERS.iter().enumerate() {
            assert!(
                f.keyword.bytes().all(|b| b.is_ascii_lowercase()),
                "{}",
                f.keyword
            );
            assert!(
                FILTERS[..i].iter().all(|g| g.keyword != f.keyword),
                "{} twice",
                f.keyword
            );
            assert!(f.example.starts_with(&format!("{}:", f.keyword)));
        }
    }

    #[test]
    fn every_example_reads_and_needs_what_the_kind_says() {
        for f in FILTERS {
            // The examples use Windows paths.
            if !cfg!(windows) && f.example.contains(":\\") {
                continue;
            }
            assert!(parse(f.example, &CLOCK).is_ok(), "{}", f.example);
            let (_, example) = f.example.split_once(':').unwrap();
            let example = example.trim_matches('"');
            build(f, example, false, &CLOCK).unwrap_or_else(|e| panic!("{e}"));
            // Values with and without a path separator, where the filter
            // takes them.
            for value in [example, "", "tax", "a/b", r"a\b", "2024/beach"] {
                let Ok(t) = build(f, value, false, &CLOCK) else {
                    continue;
                };
                let typed = value.contains('\\') || value.contains('/');
                let want = match f.needs() {
                    Needs::Entry => false,
                    Needs::FullPath => true,
                    Needs::FullPathWhenTyped => typed,
                };
                assert_eq!(t.needs_path(), want, "{}:{value}", f.keyword);
            }
        }
    }

    #[test]
    fn values_that_could_never_match_are_refused() {
        let ext = find("ext").unwrap();
        assert!(build(ext, "tar.gz", false, &CLOCK).is_err());
        assert!(build(ext, ".gz;.PDF", false, &CLOCK).is_ok());
        if cfg!(windows) {
            assert!(build(ext, "jp?", false, &CLOCK).is_err());
            assert!(build(ext, "*", false, &CLOCK).is_err());
        }
        for k in ["in", "parent"] {
            let f = find(k).unwrap();
            assert!(build(f, "tax", false, &CLOCK).is_err(), "{k}");
            let top = if cfg!(windows) { "C:" } else { "/" };
            assert!(build(f, top, false, &CLOCK).is_ok(), "{k}");
            let deep = if cfg!(windows) { "c:/a b/" } else { "/a b/" };
            assert!(build(f, deep, false, &CLOCK).is_ok(), "{k}");
            if cfg!(windows) {
                for bad in ["C:/photo*", "C:/a?", "C:tax", r"\\", r"\\\x"] {
                    assert!(build(f, bad, false, &CLOCK).is_err(), "{k}:{bad}");
                }
                assert!(build(f, r"\\server\share", false, &CLOCK).is_ok(), "{k}");
            }
        }
    }

    #[test]
    fn groups_hold_lower_case_extensions_without_dots() {
        for f in FILTERS {
            if let Kind::Group(list) = f.kind {
                assert!(!list.is_empty());
                for e in list {
                    assert!(
                        !e.starts_with('.') && *e == e.to_lowercase(),
                        "{}: {e}",
                        f.keyword
                    );
                }
            }
        }
    }

    #[test]
    fn attribute_letters() {
        assert!(build(find("attrib").unwrap(), "HS", false, &CLOCK).is_ok());
        assert!(build(find("attrib").unwrap(), "r", false, &CLOCK).is_err());
        assert!(build(find("attrib").unwrap(), "q", false, &CLOCK).is_err());
        assert!(build(find("attrib").unwrap(), "", false, &CLOCK).is_err());
    }
}
