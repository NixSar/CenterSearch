//! `centersearch-preview`: draws or reads one file for the preview pane. It is told
//! what to do on its standard input and answers on its standard output
//! ([`preview`]). It ends when its input closes.

#![cfg_attr(windows, windows_subsystem = "windows")]

mod document;
mod ffmpeg;
mod markdown;
mod music;
mod shut_in;
mod text_file;
mod video;

use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::sync::mpsc::{self, Receiver};
use std::thread;

use core_protocol::images::{IMAGE_EXTENSIONS, PHOTOSHOP};
use core_protocol::message::{MAX_PREVIEW_BYTES, Mark};
use core_protocol::sounds::is_music;
use core_protocol::videos::{VIDEO_OR_TEXT, is_video};
use image::codecs::jpeg::JpegEncoder;
use image::imageops::{self, FilterType};
use image::{ImageFormat, RgbImage};
use pictures::decode::{Kind, RAW_ENDINGS, SHOWING, decode_within, kind};
use pictures::psd;
use preview::{Ask, Source, Told, read, write};

pub const NOT_READ: &str = "The file could not be opened.";

/// Something that can be read from any place.
pub trait Bytes: Read + Seek + Send {}
impl<T: Read + Seek + Send> Bytes for T {}

/// The next message; the program ends when no more come.
pub type Asks = Receiver<(Ask, Vec<u8>)>;

fn main() {
    // Nothing is waited for on another thread yet: what is given up here,
    // Linux takes from this thread and those it starts later.
    let Ok((Ask::Open { source, ending }, bytes)) = read::<Ask>(&mut io::stdin().lock()) else {
        return;
    };
    let file = match open(source, bytes) {
        Ok(file) => file,
        Err(why) => return tell(&Told::Failed(why), &[]),
    };
    let (send, asks) = mpsc::channel();
    // On a thread of its own, so the program ends in the middle of a file
    // when nobody waits for it.
    thread::spawn(move || {
        let mut input = io::stdin().lock();
        while let Ok(ask) = read::<Ask>(&mut input) {
            if send.send(ask).is_err() {
                break;
            }
        }
        std::process::exit(0);
    });
    if let Err(why) = run(file, &ending, &asks) {
        tell(&Told::Failed(why), &[]);
    }
}

/// Answers. With nobody listening there is nothing left to do.
pub fn tell(told: &Told, bytes: &[u8]) {
    if write(&mut io::stdout().lock(), told, bytes).is_err() {
        std::process::exit(0);
    }
}

/// The file, with this program shut in before a byte of it is read. A
/// program the service started is shut in already.
fn open(source: Source, bytes: Vec<u8>) -> Result<Box<dyn Bytes>, String> {
    let file: Box<dyn Bytes> = match source {
        // Not a pipe or a device: opening one could wait for ever.
        Source::Path(path) if !std::fs::metadata(&path).is_ok_and(|m| m.is_file()) => {
            return Err(NOT_READ.into());
        }
        Source::Path(path) => Box::new(File::open(path).map_err(|_| NOT_READ)?),
        Source::Handed(number) => {
            let mut handed = plugin_sdk::handed_files();
            return Ok(Box::new(handed(number).map_err(|_| NOT_READ)?));
        }
        Source::Bytes => Box::new(Cursor::new(bytes)),
    };
    shut_in::shut_in().map_err(|e| {
        format!("The file is not shown, because the preview program could not be kept away from your other files: {e}.")
    })?;
    Ok(file)
}

fn run(mut file: Box<dyn Bytes>, ending: &str, asks: &Asks) -> Result<(), String> {
    if is_video(ending) || is_music(ending) {
        return video::run(file, ending, asks);
    }
    if ending == VIDEO_OR_TEXT && video::is_stream(&start_of(&mut file)?) {
        return video::run(file, ending, asks);
    }
    if ending == PHOTOSHOP {
        return image(&psd::decode(file, &SHOWING)?, asks);
    }
    if !IMAGE_EXTENSIONS.contains(&ending) {
        return text_file::run(file, asks, ending);
    }
    let start = start_of(&mut file)?;
    if !RAW_ENDINGS.contains(&ending) && kind(&start) == Kind::Pdf {
        return document::run(file, asks);
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|_| NOT_READ)?;
    drop(file);
    let picture = decode_within(&bytes, ending, &SHOWING)?;
    drop(bytes);
    image(&picture, asks)
}

/// Draws a picture as often as it is asked for.
fn image(picture: &RgbImage, asks: &Asks) -> Result<(), String> {
    tell(&Told::Opened { pages: 0 }, &[]);
    while let Ok((ask, _)) = asks.recv() {
        if let Ask::Show {
            width,
            height,
            as_jpeg,
            ..
        } = ask
        {
            show(0, &fitted(picture, width, height), Vec::new(), as_jpeg)?;
        }
    }
    Ok(())
}

/// The first bytes of the file, which is then at its beginning again.
fn start_of(file: &mut Box<dyn Bytes>) -> Result<Vec<u8>, String> {
    let mut start = Vec::new();
    file.by_ref()
        .take(1024)
        .read_to_end(&mut start)
        .and_then(|_| file.seek(SeekFrom::Start(0)))
        .map_err(|_| NOT_READ)?;
    Ok(start)
}

/// The size of something `width` by `height` in the room, its shape kept;
/// never larger than it is.
fn fit(width: u32, height: u32, room: (u32, u32)) -> (u32, u32) {
    let share = |side: u32, room: u32| f64::from(room.max(1)) / f64::from(side.max(1));
    let scale = share(width, room.0).min(share(height, room.1)).min(1.0);
    let side = |side: u32| ((f64::from(side) * scale).round() as u32).max(1);
    (side(width), side(height))
}

fn fitted(picture: &RgbImage, width: u32, height: u32) -> RgbImage {
    let (w, h) = fit(picture.width(), picture.height(), (width, height));
    if (w, h) == picture.dimensions() {
        return picture.clone();
    }
    // Far larger: every point is the average of those it stands for.
    if picture.width() / w >= 2 && picture.height() / h >= 2 {
        imageops::thumbnail(picture, w, h)
    } else {
        imageops::resize(picture, w, h, FilterType::Triangle)
    }
}

/// Tells a drawn page.
pub fn show(page: u32, picture: &RgbImage, marks: Vec<Mark>, as_jpeg: bool) -> Result<(), String> {
    let told = Told::Picture {
        page,
        width: picture.width(),
        height: picture.height(),
        marks,
    };
    if as_jpeg {
        tell(&told, &jpeg(picture)?);
    } else {
        tell(&told, picture.as_raw());
    }
    Ok(())
}

/// The picture as a JPEG that fits a message: coarser until it does.
fn jpeg(picture: &RgbImage) -> Result<Vec<u8>, String> {
    for quality in [88, 70, 45, 20] {
        let mut bytes = Vec::new();
        picture
            .write_with_encoder(JpegEncoder::new_with_quality(&mut bytes, quality))
            .map_err(|_| "The preview could not be made.")?;
        if bytes.len() <= MAX_PREVIEW_BYTES {
            return Ok(bytes);
        }
    }
    Err("The preview is too large to send.".into())
}

/// The picture as a BMP file, which takes no time to make.
pub fn bmp(picture: &RgbImage) -> Result<Vec<u8>, String> {
    let mut bytes = Cursor::new(Vec::new());
    picture
        .write_to(&mut bytes, ImageFormat::Bmp)
        .and_then(|()| bytes.flush().map_err(Into::into))
        .map_err(|_| "The page could not be drawn.")?;
    Ok(bytes.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgb;

    #[test]
    fn a_picture_fits_the_room_and_is_never_enlarged() {
        assert_eq!(fit(4000, 3000, (800, 900)), (800, 600));
        assert_eq!(fit(3000, 4000, (800, 900)), (675, 900));
        assert_eq!(fit(32, 32, (800, 900)), (32, 32));
        assert_eq!(fit(100_000, 1, (800, 900)), (800, 1));
        assert_eq!(fit(10, 10, (0, 0)), (1, 1));
    }

    #[test]
    fn a_picture_keeps_its_colour_when_made_smaller() {
        let picture = RgbImage::from_pixel(900, 600, Rgb([200, 100, 50]));
        for room in [(300, 300), (700, 700), (900, 600)] {
            let small = fitted(&picture, room.0, room.1);
            assert_eq!(small.get_pixel(5, 5).0, [200, 100, 50], "{room:?}");
            assert!(small.width() <= room.0 && small.height() <= room.1);
        }
    }

    #[test]
    fn a_jpeg_fits_a_message() {
        let mut n = 1u32;
        let noise = RgbImage::from_fn(3000, 3000, |_, _| {
            n = n.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            Rgb([(n >> 8) as u8, (n >> 16) as u8, (n >> 24) as u8])
        });
        let bytes = jpeg(&noise).unwrap();
        assert!(bytes.len() <= MAX_PREVIEW_BYTES);
        assert_eq!(&bytes[..2], [0xFF, 0xD8]);
    }
}
