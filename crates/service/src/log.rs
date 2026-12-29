//! Plain log lines: time (UTC), level, message.
//!
//! Files, folders and drives are named by their full path. Callers never put
//! text read from files, search words or passwords in a message.

use std::fmt::Display;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// Size of one log file before the next is started.
pub const FILE_BYTES: u64 = 1 << 20;
/// Log files kept, the current one included.
pub const FILES_KEPT: usize = 5;

const NAME: &str = "service";

enum Target {
    Folder {
        dir: PathBuf,
        file: Option<File>,
        size: u64,
    },
    Stderr,
    Nowhere,
}

pub struct Log {
    target: Mutex<Target>,
}

impl Log {
    /// Files `service.log`, `service.1.log` ... in `dir`.
    pub fn to_folder(dir: &Path) -> Self {
        Self {
            target: Mutex::new(Target::Folder {
                dir: dir.to_path_buf(),
                file: None,
                size: 0,
            }),
        }
    }

    pub fn to_stderr() -> Self {
        Self {
            target: Mutex::new(Target::Stderr),
        }
    }

    pub fn nowhere() -> Self {
        Self {
            target: Mutex::new(Target::Nowhere),
        }
    }

    pub fn info(&self, msg: impl Display) {
        self.line("INFO", msg);
    }

    pub fn warn(&self, msg: impl Display) {
        self.line("WARN", msg);
    }

    pub fn error(&self, msg: impl Display) {
        self.line("ERROR", msg);
    }

    fn line(&self, level: &str, msg: impl Display) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let text = format!("{} {level} {}\n", utc_text(now), one_line(&msg.to_string()));
        let mut t = self.target.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *t {
            Target::Stderr => {
                let _ = io::stderr().write_all(text.as_bytes());
            }
            Target::Nowhere => {}
            Target::Folder { dir, file, size } => {
                if file.is_some() && *size + text.len() as u64 > FILE_BYTES {
                    *file = None;
                    rotate(dir);
                }
                if file.is_none() {
                    let path = dir.join(format!("{NAME}.log"));
                    *size = fs::metadata(&path).map_or(0, |m| m.len());
                    if *size + text.len() as u64 > FILE_BYTES {
                        rotate(dir);
                        *size = 0;
                    }
                    *file = OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                        .ok();
                }
                if let Some(f) = file
                    && f.write_all(text.as_bytes()).is_ok()
                {
                    *size += text.len() as u64;
                }
            }
        }
    }
}

/// With line breaks and control characters written as codes.
fn one_line(msg: &str) -> String {
    let mut line = String::with_capacity(msg.len());
    for c in msg.chars() {
        if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
            line.extend(c.escape_default());
        } else {
            line.push(c);
        }
    }
    line
}

/// `service.log` becomes `service.1.log`, and so on; the oldest goes.
fn rotate(dir: &Path) {
    let name = |i: usize| {
        if i == 0 {
            dir.join(format!("{NAME}.log"))
        } else {
            dir.join(format!("{NAME}.{i}.log"))
        }
    };
    let _ = fs::remove_file(name(FILES_KEPT - 1));
    for i in (0..FILES_KEPT - 1).rev() {
        let _ = fs::rename(name(i), name(i + 1));
    }
}

/// `2026-12-03T09:30:00Z`.
pub fn utc_text(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rest = secs.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest / 60 % 60,
        rest % 60
    )
}

/// Year, month, day of a day count from 1970-01-01 (H. Hinnant's
/// days-to-civil method).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A file's name may hold line breaks (Linux): it cannot make up lines
    /// of its own.
    #[test]
    fn an_entry_stays_one_line() {
        let dir = test_folders::small()
            .join("unit")
            .join("service")
            .join("log-lines");
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = Log::to_folder(&dir);
        log.warn("/data/a\n2026-12-03 INFO b\u{1b}\u{2028}é.pdf: not read");
        log.info(r"C:\new\r.txt");
        let text = fs::read_to_string(dir.join("service.log")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(
            lines[0].ends_with(r" WARN /data/a\n2026-12-03 INFO b\u{1b}\u{2028}é.pdf: not read"),
            "{text}"
        );
        assert!(lines[1].ends_with(r" INFO C:\new\r.txt"), "{text}");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn dates_read_right() {
        assert_eq!(utc_text(0), "1970-01-01T00:00:00Z");
        // 2026-12-03 00:00 UTC.
        assert_eq!(utc_text(1_796_256_000), "2026-12-03T00:00:00Z");
        assert_eq!(utc_text(951_782_400 + 3661), "2000-02-29T01:01:01Z");
    }
}
