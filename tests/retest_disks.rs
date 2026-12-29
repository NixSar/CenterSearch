//! The test VMs' test disks, from the list their setup scripts write.

use std::fs;
use std::path::PathBuf;

#[cfg(windows)]
const DISK_LIST: &str = r"C:\CenterSearch\testdisks.json";
#[cfg(unix)]
const DISK_LIST: &str = "/var/tmp/CenterSearch/testdisks.json";

/// The value of `key` for the test disk whose `by` is `value`.
pub fn value(by: &str, value: &str, key: &str) -> String {
    let text = fs::read_to_string(DISK_LIST).unwrap_or_else(|e| panic!("{DISK_LIST}: {e}"));
    records(&text)
        .into_iter()
        .find_map(|r| (field(r, by)? == value).then(|| field(r, key))?)
        .unwrap_or_else(|| panic!("no disk with {by} {value} in {DISK_LIST}"))
}

/// A fresh folder `name` on the FAT32 or exFAT test disk.
pub fn folder_on(file_system: &str, name: &str) -> PathBuf {
    let volume = PathBuf::from(value("FileSystem", file_system, "VolumePath"));
    assert!(
        volume.is_dir(),
        "the {file_system} test disk is not attached"
    );
    let dir = volume.join("CenterSearch-tests").join(name);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// The records (`{...}`) of the list; braces inside quoted text, as in
/// `Volume{...}`, belong to the text.
fn records(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut quoted, mut escaped, mut start) = (false, false, None);
    for (i, c) in text.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            '{' if !quoted => start = Some(i + 1),
            '}' if !quoted => {
                if let Some(s) = start.take() {
                    out.push(&text[s..i]);
                }
            }
            _ => {}
        }
    }
    out
}

/// The text value of `key` in one record.
fn field(record: &str, key: &str) -> Option<String> {
    let rest = record.split(&format!("\"{key}\"")).nth(1)?;
    let rest = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}
