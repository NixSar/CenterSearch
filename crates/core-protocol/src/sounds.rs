//! Music files: which they are, and what is told of one.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;

/// A file with one of these extensions, in any letter case, is music. The
/// other files of the `audio:` filter, `mid` and `midi`, hold notes and no
/// sound.
pub const MUSIC_EXTENSIONS: [&str; 15] = [
    "mp3", "flac", "wav", "aac", "m4a", "ogg", "opus", "wma", "aiff", "ape", "aif", "m4b", "mka",
    "wv", "mp2",
];
/// Characters of each text of [`MusicFacts`], at most.
pub const MAX_TAG: usize = 300;

/// Whether a file with this extension, in small letters, is music.
pub fn is_music(extension: &str) -> bool {
    MUSIC_EXTENSIONS.contains(&extension)
}

/// What a music file says of itself; a text is empty when it does not.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct MusicFacts {
    /// In milliseconds; 0 when the file does not say.
    pub length: u64,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub year: String,
    /// As "MP3, 320 kb/s".
    pub format: String,
}

impl MusicFacts {
    pub fn check(&self) -> Result<(), ProtocolError> {
        let texts = [
            &self.title,
            &self.artist,
            &self.album,
            &self.year,
            &self.format,
        ];
        // One line each, however it is shown.
        let fits =
            |text: &String| text.chars().count() <= MAX_TAG && !text.chars().any(char::is_control);
        if texts.into_iter().all(fits) {
            Ok(())
        } else {
            Err(ProtocolError::Invalid("text of a music file"))
        }
    }
}
