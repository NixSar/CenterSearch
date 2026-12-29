//! Work on files: what Settings > Plugins shows and asks for, and what a
//! worker reports about itself.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;
use crate::message::{MAX_LABEL, MAX_MESSAGE, MAX_PATH};
use crate::validate::{self, Validate};

/// A file with one of these extensions, in any letter case, is an image.
pub const IMAGE_EXTENSIONS: [&str; 22] = [
    "jpg", "jpeg", "png", "webp", "bmp", "gif", "tif", "tiff", "avif", "heic", "heif", "pdf",
    "arw", "cr2", "cr3", "nef", "dng", "raf", "orf", "rw2", "pef", "srw",
];
/// A Photoshop file is shown as an image is; its text is not read.
pub const PHOTOSHOP: &str = "psd";
/// An image over this size is not handed to a worker.
pub const MAX_IMAGE_BYTES: u64 = 256 * 1024 * 1024;
/// Bytes of a password, at most.
pub const MAX_PASSWORD: usize = 1024;
/// Characters of a new password, at least.
pub const MIN_PASSWORD: usize = 8;
/// Model files one plugin brings, at most.
pub const MAX_MODELS: usize = 16;
/// Endings of the files a plugin reads as documents, at most, and the
/// characters of one.
pub const MAX_ENDINGS: usize = 256;
pub const MAX_ENDING: usize = 32;
/// Notices in one status, at most.
pub const MAX_IMAGE_NOTICES: usize = 16;

/// A kind of work done on an image.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WorkKind {
    /// Reading the text in a picture or PDF file.
    Ocr,
    /// Sorting it into categories and describing it. No plugin of
    /// CenterSearch does this.
    Tag,
    /// Finding the faces in it. No plugin of CenterSearch does this.
    Faces,
    /// Taking the text out of a document.
    Text,
}

impl WorkKind {
    pub const ALL: [Self; 4] = [Self::Ocr, Self::Tag, Self::Faces, Self::Text];

    /// Its name in `plugin.toml` and in the settings file.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ocr => "ocr",
            Self::Tag => "tag",
            Self::Faces => "faces",
            Self::Text => "text",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// Whether this is a file's ending as plugins get it: in small letters,
/// without the dot.
pub fn ending_ok(ending: &str) -> bool {
    !ending.is_empty()
        && ending.chars().count() <= MAX_ENDING
        && ending.to_lowercase() == ending
        && !ending.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(
                    c,
                    '.' | ',' | ';' | '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'
                )
        })
}

/// The endings in a list as a person types it: `log, .rs *.py`. What is
/// none is left out.
pub fn endings_of(typed: &str) -> Vec<String> {
    let mut endings: Vec<String> = Vec::new();
    for word in typed.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        let word = word.trim_start_matches('*').trim_start_matches('.');
        let ending = word.to_lowercase();
        if ending_ok(&ending) && !endings.contains(&ending) && endings.len() < MAX_ENDINGS {
            endings.push(ending);
        }
    }
    endings
}

/// A model's file name in its plugin file: a plain file name.
pub fn model_file_ok(file: &str) -> bool {
    !file.is_empty()
        && file.len() <= MAX_LABEL
        && !file.starts_with('.')
        && !file
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | ':'))
}

/// What protects the key of what plugins keep, together with this
/// computer's key store.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Protection {
    /// Not chosen yet.
    #[default]
    None,
    Password,
    KeyFile,
    /// A password and a key file.
    Both,
}

impl Protection {
    pub fn has_password(self) -> bool {
        matches!(self, Self::Password | Self::Both)
    }

    pub fn has_key_file(self) -> bool {
        matches!(self, Self::KeyFile | Self::Both)
    }
}

/// A password on its way from the tray app to the service. It is not
/// shown when a message is printed, and overwritten with zeros when it is
/// dropped.
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Default)]
pub struct Password(pub String);

impl zeroize::Zeroize for Password {
    fn zeroize(&mut self) {
        self.0.zeroize();
    }
}

impl Drop for Password {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(self);
    }
}

impl std::fmt::Debug for Password {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Password(…)")
    }
}

/// What plugins keep and the work on files, in a status answer.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct ImagesStatus {
    /// A plugin that works on files is enabled.
    pub on: bool,
    pub protection: Protection,
    /// The key is not there: nothing is read, stored or found.
    pub locked: bool,
    /// When it was locked, in milliseconds since 1970: it tells one lock
    /// from the next. 0 while it is not locked.
    pub locked_at: u64,
    /// Why it cannot be unlocked whatever password is typed, such as a key
    /// file that is not there; empty otherwise.
    pub problem: String,
    /// The password is asked for at every start of the service.
    pub ask_password: bool,
    /// This computer has a key store the password can be kept in.
    pub can_keep_password: bool,
    /// The key file's path; empty without one.
    pub key_file: String,
    /// Images known.
    pub images: u64,
    /// The size on disk of the file that holds what was read; 0 without
    /// one.
    pub stored_bytes: u64,
    /// Something is stored in it, also while it is locked: emptied, the
    /// file keeps its size.
    pub stored_any: bool,
    /// One entry per kind of work.
    pub work: Vec<WorkStatus>,
    /// Lines for the page and the window, such as "Image search is locked".
    pub notices: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct WorkStatus {
    pub task: WorkKind,
    pub waiting: u64,
    pub done: u64,
    pub failed: u64,
    pub skipped: u64,
    /// Files the system does not let CenterSearch open.
    pub no_access: u64,
    /// Files that are online and not on the disk.
    pub online_only: u64,
    /// Files that have more text than is stored of one.
    pub cut: u64,
    /// Images per minute now; 0 while nothing is worked on.
    pub per_minute: f32,
    /// The worker that does it: its plugin's name in requests; empty
    /// when none is enabled.
    pub worker: String,
}

/// What a worker runs on, reported once it has taken its settings and again
/// when that changes.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Hardware {
    /// The GPU's, NPU's or CPU's name.
    pub name: String,
    pub memory_mb: u64,
    /// "GPU", "NPU" or "CPU", in the worker's words.
    pub device: String,
}

impl Hardware {
    /// One line for the page.
    pub fn line(&self) -> String {
        let memory = match self.memory_mb {
            0 => String::new(),
            mb if mb >= 1024 => format!(", {:.0} GB", mb as f64 / 1024.0),
            mb => format!(", {mb} MB"),
        };
        // "CPU" needs no "(CPU)" after it.
        let said = self.device.is_empty() || self.device.eq_ignore_ascii_case(&self.name);
        match said {
            true => format!("{}{memory}", self.name),
            false => format!("{} ({}){memory}", self.name, self.device),
        }
    }
}

impl Validate for Hardware {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::non_empty_text(&self.name, MAX_LABEL, "hardware name")?;
        validate::text(&self.device, MAX_LABEL, "hardware device")
    }
}

impl Validate for ImagesStatus {
    fn validate(&self) -> Result<(), ProtocolError> {
        validate::text(&self.key_file, MAX_PATH, "key file")?;
        validate::text(&self.problem, MAX_MESSAGE, "problem")?;
        validate::count(&self.work, WorkKind::ALL.len(), "too many kinds of work")?;
        for work in &self.work {
            if !work.per_minute.is_finite() || work.per_minute < 0.0 {
                return Err(ProtocolError::Invalid("speed"));
            }
            validate::text(&work.worker, MAX_LABEL, "worker")?;
        }
        validate::count(&self.notices, MAX_IMAGE_NOTICES, "too many notices")?;
        self.notices
            .iter()
            .try_for_each(|n| validate::text(n, MAX_MESSAGE, "notice"))
    }
}

#[cfg(test)]
#[path = "images_tests.rs"]
mod tests;
