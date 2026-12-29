//! A picture file's bytes to pixels, upright.

use std::io::Cursor;

use image::metadata::Orientation;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Rgb, RgbImage, RgbaImage};

use crate::raw;

/// The longest side a picture may have, in pixels.
pub const MAX_SIDE: u32 = 20_000;
/// The most memory decoding one picture may take.
const MAX_DECODE_BYTES: u64 = 1 << 30;

/// How large a picture may be, and what is behind its clear parts.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// The longest side, in pixels.
    pub side: u32,
    /// The most memory decoding it may take.
    pub bytes: u64,
    /// Clear parts become white. Otherwise they keep the colour the file
    /// has for them.
    pub white: bool,
}

impl Limits {
    /// Whether a decoded picture of this many bytes is within them.
    pub fn fits(&self, bytes: u64) -> bool {
        bytes <= self.bytes
    }
}

/// For reading text.
pub const READING: Limits = Limits {
    side: MAX_SIDE,
    bytes: MAX_DECODE_BYTES,
    white: false,
};
/// For showing: whatever the computer's memory takes.
pub const SHOWING: Limits = Limits {
    side: 1 << 20,
    bytes: 1 << 40,
    white: true,
};
const UNREADABLE: &str = "The image is damaged, too large or of a kind that is not read.";

/// The file endings of camera RAW files.
pub const RAW_ENDINGS: [&str; 10] = [
    "arw", "cr2", "cr3", "nef", "dng", "raf", "orf", "rw2", "pef", "srw",
];

/// What a file is, by its first bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Avif,
    Heic,
    Pdf,
    /// Anything else: one of the common picture formats, or nothing known.
    Other,
}

/// Tells AVIF, HEIC and PDF by their first bytes.
pub fn kind(bytes: &[u8]) -> Kind {
    // A PDF starts with these words, after some stray bytes at most; a
    // picture that happens to carry them is still a picture.
    let start = &bytes[..bytes.len().min(1024)];
    if image::guess_format(bytes).is_err() && start.windows(5).any(|w| w == b"%PDF-") {
        return Kind::Pdf;
    }
    // Both are boxes of the same family; the first box names its brands.
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return Kind::Other;
    }
    let size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    let brands = &bytes[8..size.clamp(16, bytes.len())];
    let has = |names: &[&[u8; 4]]| {
        // The major brand, then (after 4 bytes of version) the others.
        brands
            .as_chunks::<4>()
            .0
            .iter()
            .enumerate()
            .any(|(i, brand)| i != 1 && names.contains(&brand))
    };
    if has(&[b"avif", b"avis"]) {
        Kind::Avif
    } else if has(&[
        b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"msf1",
    ]) {
        Kind::Heic
    } else {
        Kind::Other
    }
}

/// Decodes a picture: JPEG, PNG, WebP, BMP, GIF (its first picture), TIFF,
/// AVIF, HEIC, or with a RAW `ending` the camera's own JPEG inside the
/// file. The picture is turned the way its file says it was taken. An
/// error is for the user.
pub fn decode(bytes: &[u8], ending: &str) -> Result<RgbImage, String> {
    decode_within(bytes, ending, &READING)
}

/// [`decode`] within other limits.
pub fn decode_within(bytes: &[u8], ending: &str, limits: &Limits) -> Result<RgbImage, String> {
    let picture = if RAW_ENDINGS.contains(&ending) {
        raw::decode_within(bytes, limits)?
    } else {
        match kind(bytes) {
            Kind::Avif | Kind::Heic => crate::heic::decode(bytes, limits)?,
            Kind::Pdf => return Err("A PDF is not a picture.".into()),
            Kind::Other => common(bytes, None, limits)?,
        }
    };
    if picture.width() == 0 || picture.height() == 0 {
        return Err("The image is empty.".into());
    }
    Ok(picture)
}

/// Decodes one of the common formats, told by its contents or given, and
/// turns it by the turn it records.
pub fn common(
    bytes: &[u8],
    format: Option<ImageFormat>,
    limits: &Limits,
) -> Result<RgbImage, String> {
    let (picture, turn) = common_with_turn(bytes, format, limits)?;
    Ok(turned(picture, turn))
}

/// As [`common`], with the recorded turn given and not applied.
pub fn common_with_turn(
    bytes: &[u8],
    format: Option<ImageFormat>,
    limits: &Limits,
) -> Result<(RgbImage, Orientation), String> {
    let reader = match format {
        Some(format) => ImageReader::with_format(Cursor::new(bytes), format),
        None => ImageReader::new(Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|_| "The image could not be read.")?,
    };
    let mut decoder = reader.into_decoder().map_err(|_| UNREADABLE)?;
    decoder
        .set_limits(for_decoder(limits))
        .map_err(|_| UNREADABLE)?;
    // The limits above cover what the decoder itself takes, not the picture
    // it hands back.
    if !limits.fits(decoder.total_bytes()) {
        return Err(UNREADABLE.into());
    }
    let turn = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let picture = DynamicImage::from_decoder(decoder).map_err(|_| UNREADABLE)?;
    let clear = picture.color().has_alpha();
    let picture = if limits.white && clear {
        over_white(&picture.into_rgba8())
    } else {
        picture.into_rgb8()
    };
    Ok((picture, turn))
}

/// The picture as it looks on white paper.
pub(crate) fn over_white(picture: &RgbaImage) -> RgbImage {
    RgbImage::from_fn(picture.width(), picture.height(), |x, y| {
        let [r, g, b, a] = picture.get_pixel(x, y).0;
        let on = |c: u8| {
            let (c, a) = (u32::from(c), u32::from(a));
            ((c * a + 255 * (255 - a) + 127) / 255) as u8
        };
        Rgb([on(r), on(g), on(b)])
    })
}

fn for_decoder(limits: &Limits) -> image::Limits {
    let mut most = image::Limits::default();
    most.max_image_width = Some(limits.side);
    most.max_image_height = Some(limits.side);
    most.max_alloc = Some(limits.bytes);
    most
}

/// The picture turned and mirrored as `turn` says.
pub fn turned(picture: RgbImage, turn: Orientation) -> RgbImage {
    if turn == Orientation::NoTransforms {
        return picture;
    }
    let mut picture = DynamicImage::ImageRgb8(picture);
    picture.apply_orientation(turn);
    picture.into_rgb8()
}

#[cfg(test)]
#[path = "decode_tests.rs"]
mod tests;
