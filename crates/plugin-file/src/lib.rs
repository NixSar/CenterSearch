//! A plugin as one file: a zip archive, named `<name>.csplugin`, with the
//! manifest `plugin.toml` at its top and everything the plugin needs
//! beside it (program, libraries, models).

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// A plugin file's ending.
pub const ENDING: &str = "csplugin";
/// The manifest's name at the top of the archive.
pub const MANIFEST: &str = "plugin.toml";
/// The largest manifest read.
pub const MAX_MANIFEST: u64 = 256 * 1024;
/// The most files and folders in a plugin file.
pub const MAX_ENTRIES: usize = 10_000;
/// The most a plugin file may unpack to.
pub const MAX_BYTES: u64 = 1 << 30;
/// Folders below one another in a plugin file, at most.
pub const MAX_DEPTH: usize = 32;

const NOT_A_PLUGIN: &str = "This is not a plugin file: it is not a zip archive. Copy the plugin file to the plugins folder again.";
const NO_MANIFEST: &str =
    "The plugin file contains no plugin.toml, so it is not one for CenterSearch.";

fn open(file: &Path) -> Result<ZipArchive<File>, String> {
    let opened =
        File::open(file).map_err(|e| format!("The plugin file could not be opened: {e}."))?;
    ZipArchive::new(opened).map_err(|_| NOT_A_PLUGIN.to_owned())
}

/// The text of the manifest in a plugin file.
pub fn manifest(file: &Path) -> Result<String, String> {
    let mut archive = open(file)?;
    let entry = archive
        .by_name(MANIFEST)
        .map_err(|_| NO_MANIFEST.to_owned())?;
    let mut text = String::new();
    entry
        .take(MAX_MANIFEST + 1)
        .read_to_string(&mut text)
        .map_err(|_| "The plugin file's plugin.toml is not text.".to_owned())?;
    if text.len() as u64 > MAX_MANIFEST {
        return Err("The plugin file's plugin.toml is larger than 256 KB.".into());
    }
    Ok(text)
}

/// Where an entry goes below the target folder; none for a name that
/// climbs out of it or is no plain path.
fn place(name: &str) -> Option<PathBuf> {
    if name.is_empty() || name.contains(['\\', ':']) || name.chars().any(char::is_control) {
        return None;
    }
    let name = name.strip_suffix('/').unwrap_or(name);
    let parts: Vec<&str> = name.split('/').collect();
    // A part that ends in a dot or a space, or names a device, is another
    // name to Windows than the one written here.
    let plain = parts.iter().all(|part| {
        let first = part.split('.').next().unwrap_or_default();
        let device = ["con", "prn", "aux", "nul"]
            .iter()
            .any(|d| first.eq_ignore_ascii_case(d))
            || (first.len() == 4
                && (first[..3].eq_ignore_ascii_case("com")
                    || first[..3].eq_ignore_ascii_case("lpt"))
                && first.ends_with(|c: char| c.is_ascii_digit()));
        !matches!(*part, "" | "." | "..") && !part.ends_with(['.', ' ']) && !device
    });
    (plain && parts.len() <= MAX_DEPTH).then(|| parts.iter().collect())
}

/// Unpacks a plugin file into the folder `to`, which is made and must not
/// be there yet. What was unpacked is removed again when it fails.
pub fn unpack(file: &Path, to: &Path) -> Result<(), String> {
    let mut archive = open(file)?;
    if archive.len() > MAX_ENTRIES {
        return Err(format!(
            "The plugin file holds more than {MAX_ENTRIES} files."
        ));
    }
    if archive.index_for_name(MANIFEST).is_none() {
        return Err(NO_MANIFEST.into());
    }
    fs::create_dir(to).map_err(|e| format!("The plugin's folder could not be made: {e}."))?;
    let unpacked = unpack_into(&mut archive, to, MAX_BYTES);
    if unpacked.is_err() {
        let _ = fs::remove_dir_all(to);
    }
    unpacked
}

/// Unpacks at most `max` bytes, counted as they are written and not as
/// the file says.
fn unpack_into(archive: &mut ZipArchive<File>, to: &Path, max: u64) -> Result<(), String> {
    let written = |e: io::Error| {
        format!("The plugin could not be unpacked: {e}. Check the free space on the drive.")
    };
    let mut left = max;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|_| {
            "The plugin file is damaged. Copy it to the plugins folder again.".to_owned()
        })?;
        let name = entry
            .name()
            .map(|name| name.into_owned())
            .map_err(|_| "The plugin file holds a name that is not text.".to_owned())?;
        let Some(below) = place(&name) else {
            return Err(format!(
                "The plugin file holds a name that is not taken: {name:?}."
            ));
        };
        if entry.is_symlink() {
            return Err(format!(
                "The plugin file holds a link, which is not taken: {name}."
            ));
        }
        let target = to.join(below);
        if entry.is_dir() {
            fs::create_dir_all(&target).map_err(written)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(written)?;
        }
        let mut out = File::create_new(&target).map_err(written)?;
        // One byte more than is left shows a file that is too large.
        let copied = io::copy(&mut (&mut entry).take(left + 1), &mut out).map_err(written)?;
        if copied > left {
            return Err("The plugin file unpacks to more than 1 GB.".into());
        }
        left -= copied;
    }
    Ok(())
}

/// What [`pack`] put into a plugin file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packed {
    pub files: usize,
    pub bytes: u64,
}

/// Makes the plugin file `file` from everything in `folder`, which holds
/// a `plugin.toml`.
pub fn pack(folder: &Path, file: &Path) -> Result<Packed, String> {
    if !folder.join(MANIFEST).is_file() {
        return Err(format!("{} holds no plugin.toml.", folder.display()));
    }
    let mut names = Vec::new();
    list(folder, Path::new(""), 0, &mut names)?;
    if names.len() > MAX_ENTRIES {
        return Err(format!("A plugin file holds at most {MAX_ENTRIES} files."));
    }
    let failed = |e: io::Error| format!("The plugin file could not be written: {e}");
    let mut writer = ZipWriter::new(File::create(file).map_err(failed)?);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .large_file(true);
    let mut packed = Packed { files: 0, bytes: 0 };
    for name in names {
        writer
            .start_file(name.as_str(), options)
            .map_err(|e| format!("The plugin file could not be written: {e}"))?;
        let mut from = File::open(folder.join(&name)).map_err(failed)?;
        packed.bytes += io::copy(&mut from, &mut writer).map_err(failed)?;
        packed.files += 1;
    }
    if packed.bytes > MAX_BYTES {
        return Err("A plugin file unpacks to at most 1 GB.".into());
    }
    let mut done = writer
        .finish()
        .map_err(|e| format!("The plugin file could not be written: {e}"))?;
    done.flush().map_err(failed)?;
    Ok(packed)
}

/// The files below `folder`, by their names with `/` between the parts,
/// in order.
fn list(folder: &Path, below: &Path, depth: usize, names: &mut Vec<String>) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!(
            "Folders lie more than {MAX_DEPTH} deep in {}.",
            folder.display()
        ));
    }
    let read = |e: io::Error| format!("{} could not be read: {e}", folder.join(below).display());
    let mut entries: Vec<_> = fs::read_dir(folder.join(below))
        .map_err(read)?
        .collect::<Result<_, _>>()
        .map_err(read)?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let kind = entry.file_type().map_err(read)?;
        let path = below.join(entry.file_name());
        if kind.is_dir() {
            list(folder, &path, depth + 1, names)?;
        } else if kind.is_file() {
            let name = path
                .iter()
                .map(|part| part.to_str())
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| format!("A file name in {} is not text.", folder.display()))?
                .join("/");
            names.push(name);
        } else {
            return Err(format!(
                "{} is a link, which a plugin file does not take.",
                path.display()
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
