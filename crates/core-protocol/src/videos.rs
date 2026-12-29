//! Video files: which they are, and what is told of one.

use serde::{Deserialize, Serialize};

use crate::ProtocolError;

/// A file with one of these extensions, in any letter case, is a video.
pub const VIDEO_EXTENSIONS: [&str; 19] = [
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "mpg", "mpeg", "flv", "3gp", "ts", "mts",
    "m2ts", "vob", "ogv", "3g2", "mpe", "qt",
];
/// Of these, a video or a text file: its contents tell.
pub const VIDEO_OR_TEXT: &str = "ts";
/// The longest side of a video, at most, in pixels.
pub const MAX_VIDEO_SIDE: u32 = 65_536;

/// Whether a file with this extension, in small letters, is a video
/// whatever its contents are.
pub fn is_video(extension: &str) -> bool {
    may_be_video(extension) && extension != VIDEO_OR_TEXT
}

pub fn may_be_video(extension: &str) -> bool {
    VIDEO_EXTENSIONS.contains(&extension)
}

/// A video's length, and its size as it is shown.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VideoFacts {
    /// In milliseconds; 0 when the file does not say.
    pub length: u64,
    pub width: u32,
    pub height: u32,
}

impl VideoFacts {
    pub fn check(&self) -> Result<(), ProtocolError> {
        let sides = 1..=MAX_VIDEO_SIDE;
        if sides.contains(&self.width) && sides.contains(&self.height) {
            Ok(())
        } else {
            Err(ProtocolError::Invalid("video size"))
        }
    }
}
