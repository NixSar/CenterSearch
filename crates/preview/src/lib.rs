//! The preview pane's messages: what is asked of `centersearch-preview`,
//! the program that draws one file, and what it answers.
//!
//! One program draws one file. It ends when its input closes; whoever
//! started it ends it at once by dropping [`Program`].

pub mod markdown;
mod program;
pub mod text;

use std::io::{self, Read, Write};

use core_protocol::message::{Mark, MarkTerm};
use core_protocol::sounds::MusicFacts;
use core_protocol::videos::VideoFacts;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub use program::{Program, STOPPED, place};

/// Where the file comes from.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Source {
    /// The program opens it itself.
    Path(String),
    /// The service opened it and handed it over under this number.
    Handed(u64),
    /// The bytes that come with the message.
    Bytes,
}

/// Which page is asked for.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Number(u32),
    /// The first with a match, or the first of all when none has one.
    FirstMatch,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Ask {
    /// The first message, once. `ending` is the file name's, in small
    /// letters.
    Open { source: Source, ending: String },
    /// What to mark. With `pages`, a PDF is looked through for the pages
    /// that hold it; `parts` are the parts of its stored text that do, of
    /// `of` in all. A text file tells the first of its parts that does.
    Find {
        terms: Vec<MarkTerm>,
        parts: Vec<u32>,
        of: u32,
        pages: bool,
    },
    /// Draws a page, or the image, to fit the room.
    Show {
        page: Page,
        width: u32,
        height: u32,
        as_jpeg: bool,
    },
    /// Draws a page as finely as text is read from it, as a BMP file.
    ForReading { page: u32 },
    /// A part of a text file, counted from 0.
    Text { part: u32 },
    /// All of a text file of at most [`MAX_WHOLE_TEXT`]; the first part of
    /// a larger one.
    WholeText,
    /// A Markdown file as blocks.
    Markdown,
    /// Goes to a place in a video or in music, in milliseconds, and shows
    /// its picture; music has none.
    /// What is made from there on carries the number `run`.
    Go {
        run: u32,
        at: u64,
        width: u32,
        height: u32,
    },
    /// The pictures and the sound up to `until`; `now` is what is shown and
    /// heard at this moment.
    More {
        run: u32,
        now: u64,
        until: u64,
        width: u32,
        height: u32,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub enum Told {
    /// The file is open: a PDF's pages, or 0 for an image.
    Opened {
        pages: u32,
    },
    /// Pages with a match and scanned pages that may hold one, in order.
    /// Told again as more are found; `done` with the last. Of a text file,
    /// its first part with a match.
    Found {
        found: Vec<u32>,
        scans: Vec<u32>,
        done: bool,
    },
    /// A drawn page. Its bytes come with the message: three for each
    /// pixel, or a file.
    Picture {
        page: u32,
        width: u32,
        height: u32,
        marks: Vec<Mark>,
    },
    /// The file is open and holds text, in this many parts. `markdown`: it
    /// can be asked for as blocks.
    Text {
        parts: u32,
        markdown: bool,
    },
    /// The file holds something else than text.
    NotText,
    /// Its text comes with the message, as UTF-8, lines ended by `\n`.
    TextPart {
        part: u32,
    },
    WholeText,
    /// A packed [`markdown::Document`] comes with the message.
    Markdown,
    /// The file is open and is a video. [`Ask::Show`] draws the picture
    /// from 10% into it.
    Video {
        facts: VideoFacts,
        sound: bool,
    },
    /// The file is open and is music. [`Ask::Show`] draws its cover, when it
    /// has one.
    Music {
        facts: MusicFacts,
        cover: bool,
    },
    /// A picture of a video at its time, in milliseconds: three bytes for
    /// each pixel.
    Frame {
        run: u32,
        at: u64,
        width: u32,
        height: u32,
    },
    /// The next sound of a video or of music: 48,000 samples a second of 16 bits, left
    /// and right in turn, without a gap from where the run began.
    Sound {
        run: u32,
    },
    /// Everything up to this time was told.
    Ready {
        run: u32,
        until: u64,
    },
    /// Everything was told: the video or the music ends here.
    Over {
        run: u32,
        at: u64,
    },
    /// The file cannot be shown, with the reason for the user.
    Failed(String),
}

pub use core_protocol::message::MAX_WHOLE_TEXT;

/// Makes the bytes that come with a message.
pub fn pack<T: Serialize>(value: &T) -> Vec<u8> {
    postcard::to_stdvec(value).unwrap_or_default()
}

/// Reads what [`pack`] made.
pub fn unpack<T: DeserializeOwned>(bytes: &[u8]) -> Option<T> {
    postcard::from_bytes(bytes).ok()
}

/// A message's own part, at most.
const MAX_MESSAGE: usize = 1024 * 1024;
/// The bytes that come with a message, at most.
const MAX_BYTES: usize = 512 * 1024 * 1024;

/// Writes a message and the bytes that come with it.
pub fn write<T: Serialize>(to: &mut impl Write, message: &T, bytes: &[u8]) -> io::Result<()> {
    let packed = postcard::to_stdvec(message).map_err(io::Error::other)?;
    if packed.len() > MAX_MESSAGE || bytes.len() > MAX_BYTES {
        return Err(io::Error::other("the message is too large"));
    }
    to.write_all(&(packed.len() as u32).to_le_bytes())?;
    to.write_all(&(bytes.len() as u32).to_le_bytes())?;
    to.write_all(&packed)?;
    to.write_all(bytes)?;
    to.flush()
}

/// Reads what [`write`] wrote.
pub fn read<T: DeserializeOwned>(from: &mut impl Read) -> io::Result<(T, Vec<u8>)> {
    let mut sizes = [0u8; 8];
    from.read_exact(&mut sizes)?;
    let size = |at: usize| {
        u32::from_le_bytes([sizes[at], sizes[at + 1], sizes[at + 2], sizes[at + 3]]) as usize
    };
    if size(0) > MAX_MESSAGE || size(4) > MAX_BYTES {
        return Err(io::Error::other("the message is too large"));
    }
    let mut packed = vec![0; size(0)];
    from.read_exact(&mut packed)?;
    // Taken as it arrives: a size alone takes no memory.
    let mut bytes = Vec::new();
    from.take(size(4) as u64).read_to_end(&mut bytes)?;
    if bytes.len() != size(4) {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let message = postcard::from_bytes(&packed).map_err(io::Error::other)?;
    Ok((message, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_and_its_bytes_arrive_as_sent() {
        let mut pipe = Vec::new();
        let shown = Told::Picture {
            page: 3,
            width: 2,
            height: 1,
            marks: vec![Mark {
                x: 0.1,
                y: 0.2,
                width: 0.3,
                height: 0.4,
            }],
        };
        write(&mut pipe, &shown, &[1, 2, 3, 4, 5, 6]).unwrap();
        write(&mut pipe, &Told::Failed("no".into()), &[]).unwrap();
        let mut from = pipe.as_slice();
        assert_eq!(
            read::<Told>(&mut from).unwrap(),
            (shown, vec![1, 2, 3, 4, 5, 6])
        );
        assert_eq!(
            read::<Told>(&mut from).unwrap(),
            (Told::Failed("no".into()), Vec::new())
        );
        assert!(read::<Told>(&mut from).is_err());
    }

    #[test]
    fn a_size_over_the_limit_and_a_cut_message_are_refused() {
        let mut huge = u32::MAX.to_le_bytes().to_vec();
        huge.extend([0; 4]);
        assert!(read::<Told>(&mut huge.as_slice()).is_err());
        let mut pipe = Vec::new();
        write(&mut pipe, &Told::Opened { pages: 1 }, &[7; 100]).unwrap();
        pipe.truncate(pipe.len() - 1);
        assert!(read::<Told>(&mut pipe.as_slice()).is_err());
    }
}
