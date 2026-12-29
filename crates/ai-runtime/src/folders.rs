//! Which files are images, and which folder worked on a path is under.

use core_protocol::images::IMAGE_EXTENSIONS;

/// The image extension of a file name, in small letters.
pub fn image_extension(name: &str) -> Option<&'static str> {
    let (stem, extension) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    IMAGE_EXTENSIONS
        .iter()
        .copied()
        .find(|known| known.eq_ignore_ascii_case(extension))
}

/// The ending of a file name, in small letters.
pub fn ending_of(name: &str) -> Option<String> {
    let (stem, ending) = name.rsplit_once('.')?;
    (!stem.is_empty() && !ending.is_empty()).then(|| ending.to_lowercase())
}

/// The folder worked on a path is under: of two, one inside the other, the
/// inner one.
pub fn folder_of<'a>(path: &str, folders: &'a [String]) -> Option<&'a str> {
    folders
        .iter()
        .filter(|folder| media_db::under(path, folder))
        .max_by_key(|folder| folder.len())
        .map(String::as_str)
}

/// True for a character that parts folders in a path on this system.
pub fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// The file name of a path.
pub fn name_of(path: &str) -> &str {
    path.rsplit(is_separator).next().unwrap_or(path)
}

#[cfg(test)]
#[path = "folders_tests.rs"]
mod tests;
