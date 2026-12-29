//! Photoshop files: the finished picture Photoshop keeps after the layers,
//! which are passed over. Its clear parts are white in it already.

use std::io::{BufReader, Read, Seek, SeekFrom};

use image::{ImageFormat, RgbImage};

use crate::decode::{Limits, common};

const DAMAGED: &str = "The image is damaged or incomplete.";
const NOT_SUPPORTED: &str = "The image is in a format that is not supported.";
const NO_PICTURE: &str = "This file was saved without a picture to show.";

/// The longest side of a file of this kind.
const MAX_SIDE: u32 = 30_000;
/// The small picture, and what tells whether there is a finished one.
const SMALL_PICTURE: u16 = 1036;
const VERSION_INFO: u16 = 1057;
/// Which colour of a table stands for clear.
const CLEAR_COLOR: u16 = 1047;
/// What a resource begins with.
const LETTERS: [&[u8; 4]; 5] = [b"8BIM", b"MeSa", b"AgHg", b"PHUT", b"DCSR"];
/// Resources looked at, at most.
const MAX_RESOURCES: usize = 10_000;
/// Before the JPEG of the small picture.
const SMALL_HEADER: u64 = 28;
const MAX_SMALL: u64 = 16 * 1024 * 1024;
/// One packed byte stands for this many at most.
const PACKED: u64 = 64;

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Bitmap,
    Grey,
    Indexed,
    Rgb,
    Cmyk,
    Lab,
}

struct Header {
    channels: u16,
    width: u32,
    height: u32,
    depth: u16,
    /// `None`: one that is not read.
    mode: Option<Mode>,
}

struct File<R> {
    from: BufReader<R>,
    size: u64,
}

impl<R: Read + Seek> File<R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut bytes = [0; N];
        self.fill(&mut bytes)?;
        Ok(bytes)
    }

    fn fill(&mut self, to: &mut [u8]) -> Result<(), String> {
        self.from.read_exact(to).map_err(|_| DAMAGED.into())
    }

    fn u16(&mut self) -> Result<u16, String> {
        self.bytes().map(u16::from_be_bytes)
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.bytes().map(u32::from_be_bytes)
    }

    fn at(&mut self) -> Result<u64, String> {
        self.from.stream_position().map_err(|_| DAMAGED.into())
    }

    fn go(&mut self, to: u64) -> Result<(), String> {
        if to > self.size {
            return Err(DAMAGED.into());
        }
        // Within what was read already, nothing is read again.
        let by = to as i64 - self.at()? as i64;
        self.from.seek_relative(by).map_err(|_| DAMAGED.into())
    }

    /// The end of a part that begins with its length, here.
    fn part(&mut self) -> Result<u64, String> {
        let length = u64::from(self.u32()?);
        let end = self.at()? + length;
        if end > self.size {
            return Err(DAMAGED.into());
        }
        Ok(end)
    }
}

/// Decodes the file's finished picture, or the small one when it was saved
/// without. An error is for the user.
pub fn decode(from: impl Read + Seek, limits: &Limits) -> Result<RgbImage, String> {
    let mut from = BufReader::with_capacity(256 * 1024, from);
    let size = from.seek(SeekFrom::End(0)).map_err(|_| DAMAGED)?;
    let mut file = File { from, size };
    file.go(0)?;
    let header = header(&mut file)?;
    let end = file.part()?;
    let mut palette = [0; 768];
    if header.mode == Some(Mode::Indexed) {
        if end - file.at()? < 768 {
            return Err(DAMAGED.into());
        }
        file.fill(&mut palette)?;
    }
    file.go(end)?;
    let end = file.part()?;
    let Resources {
        finished,
        small,
        clear,
    } = resources(&mut file, end)?;
    if let Some(clear) = clear {
        for color in 0..3 {
            palette[color * 256 + usize::from(clear)] = 255;
        }
    }
    file.go(end)?;
    let layers = file.part()?;
    file.go(layers)?;
    let kept = if finished && file.at()? < file.size {
        picture(&mut file, &header, &palette, limits)?
    } else {
        None
    };
    match (kept, small) {
        (Some(picture), _) => Ok(picture),
        (None, Some((at, length))) => {
            file.go(at)?;
            let mut jpeg = vec![0; length as usize];
            file.fill(&mut jpeg)?;
            common(&jpeg, Some(ImageFormat::Jpeg), limits)
        }
        (None, None) if finished && layers < file.size => Err(NOT_SUPPORTED.into()),
        (None, None) => Err(NO_PICTURE.into()),
    }
}

fn header<R: Read + Seek>(file: &mut File<R>) -> Result<Header, String> {
    if file.bytes()? != *b"8BPS" {
        return Err(DAMAGED.into());
    }
    if file.u16()? != 1 {
        return Err(NOT_SUPPORTED.into());
    }
    file.bytes::<6>()?;
    let channels = file.u16()?;
    let (height, width) = (file.u32()?, file.u32()?);
    let depth = file.u16()?;
    let mode = match (file.u16()?, depth) {
        (0, 1) => Some(Mode::Bitmap),
        // Two or more inks printed over each other are kept as grey.
        (1 | 8, 8 | 16 | 32) => Some(Mode::Grey),
        (2, 8) => Some(Mode::Indexed),
        (3, 8 | 16 | 32) => Some(Mode::Rgb),
        (4, 8 | 16) => Some(Mode::Cmyk),
        (9, 8 | 16) => Some(Mode::Lab),
        _ => None,
    };
    let sides = 1..=MAX_SIDE;
    if !sides.contains(&width) || !sides.contains(&height) || !(1..=56).contains(&channels) {
        return Err(DAMAGED.into());
    }
    Ok(Header {
        channels,
        width,
        height,
        depth,
        mode,
    })
}

struct Resources {
    /// There is a finished picture.
    finished: bool,
    /// Where the small one's JPEG is, and its length.
    small: Option<(u64, u64)>,
    clear: Option<u8>,
}

fn resources<R: Read + Seek>(file: &mut File<R>, end: u64) -> Result<Resources, String> {
    let mut found = Resources {
        finished: true,
        small: None,
        clear: None,
    };
    let mut left = MAX_RESOURCES;
    // Each begins with 4 letters, its number, a name and its length.
    while left > 0 && file.at()? + 12 <= end {
        left -= 1;
        let letters: [u8; 4] = file.bytes()?;
        if !LETTERS.contains(&&letters) {
            break;
        }
        let number = file.u16()?;
        let [name] = file.bytes()?;
        // With its length an even number of bytes.
        let after = file.at()? + u64::from(name | 1);
        file.go(after)?;
        let length = u64::from(file.u32()?);
        let begin = file.at()?;
        if begin + length > end {
            break;
        }
        match number {
            VERSION_INFO if length >= 5 => {
                file.u32()?;
                found.finished = file.bytes()? != [0];
            }
            CLEAR_COLOR if length >= 2 => found.clear = u8::try_from(file.u16()?).ok(),
            SMALL_PICTURE if (SMALL_HEADER + 1..=MAX_SMALL).contains(&length) => {
                // Its first number tells that it is a JPEG.
                let is_jpeg = file.u32()? == 1;
                found.small = is_jpeg.then_some((begin + SMALL_HEADER, length - SMALL_HEADER));
            }
            _ => {}
        }
        file.go((begin + length.next_multiple_of(2)).min(end))?;
    }
    Ok(found)
}

/// The finished picture; `None` when it is kept in a way that is not read.
fn picture<R: Read + Seek>(
    file: &mut File<R>,
    header: &Header,
    palette: &[u8; 768],
    limits: &Limits,
) -> Result<Option<RgbImage>, String> {
    let (width, height) = (header.width as usize, header.height as usize);
    let packed = match file.u16()? {
        0 => false,
        1 => true,
        _ => return Ok(None),
    };
    let Some(mode) = header.mode else {
        return Ok(None);
    };
    // The planes of its colours; any others are clearness and selections.
    let planes = match mode {
        Mode::Bitmap | Mode::Grey | Mode::Indexed => 1,
        Mode::Rgb | Mode::Lab => 3,
        Mode::Cmyk => 4,
    };
    if usize::from(header.channels) < planes {
        return Err(DAMAGED.into());
    }
    let line = (width * usize::from(header.depth)).div_ceil(8);
    let rows = planes * height;
    // How long each packed row is, plane after plane.
    let mut lengths = Vec::new();
    if packed {
        let mut bytes = vec![0; usize::from(header.channels) * height * 2];
        file.fill(&mut bytes)?;
        let all = bytes.as_chunks::<2>().0.iter();
        lengths.extend(all.take(rows).map(|two| u16::from_be_bytes(*two)));
    }
    // Memory is taken only for what the file can hold.
    let left = file.size - file.at()?;
    let needed = (line * rows) as u64;
    let kept: u64 = lengths.iter().map(|n| u64::from(*n)).sum();
    if packed && (kept > left || needed > kept * PACKED) || !packed && needed > left {
        return Err(DAMAGED.into());
    }
    let size = width * height * 3;
    if !limits.fits(size as u64) || header.width.max(header.height) > limits.side {
        return Err("The image is too large.".into());
    }
    let mut pixels = vec![0u8; size];
    let (mut row, mut short, mut points) = (vec![0; line], Vec::new(), vec![0; width]);
    for number in 0..rows {
        match lengths.get(number) {
            Some(length) => {
                short.resize(usize::from(*length), 0);
                file.fill(&mut short)?;
                unpack(&short, &mut row).ok_or(DAMAGED)?;
            }
            None => file.fill(&mut row)?,
        }
        if mode == Mode::Bitmap {
            for (x, point) in points.iter_mut().enumerate() {
                *point = if row[x / 8] & (0x80 >> (x % 8)) == 0 {
                    255
                } else {
                    0
                };
            }
        } else {
            to_bytes(&row, header.depth, &mut points);
        }
        let (plane, y) = (number / height, number % height);
        let begin = y * width * 3;
        let to = pixels[begin..begin + width * 3].as_chunks_mut::<3>().0;
        for (to, point) in to.iter_mut().zip(&points) {
            match (mode, plane) {
                (Mode::Bitmap | Mode::Grey, _) => *to = [*point; 3],
                (Mode::Indexed, _) => {
                    *to = [0, 256, 512].map(|color| palette[color + usize::from(*point)]);
                }
                // Black ink; as all inks, 255 is none of it.
                (Mode::Cmyk, 3) => {
                    *to = to.map(|c| ((u32::from(c) * u32::from(*point) + 127) / 255) as u8);
                }
                _ => to[plane] = *point,
            }
        }
    }
    if mode == Mode::Lab {
        for pixel in pixels.as_chunks_mut::<3>().0 {
            *pixel = from_lab(*pixel);
        }
    }
    Ok(RgbImage::from_raw(header.width, header.height, pixels))
}

/// Unpacks a row: a count below 0 repeats the byte after it, another is
/// before that many as they are. `None` when it gives less than a row.
fn unpack(mut from: &[u8], to: &mut [u8]) -> Option<()> {
    let mut at = 0;
    while at < to.len() {
        let (count, rest) = from.split_first()?;
        from = rest;
        let room = to.len() - at;
        match *count {
            128 => {}
            count @ 0..128 => {
                let count = usize::from(count) + 1;
                let (as_is, rest) = from.split_at_checked(count)?;
                from = rest;
                let fits = count.min(room);
                to[at..at + fits].copy_from_slice(&as_is[..fits]);
                at += fits;
            }
            count => {
                let (byte, rest) = from.split_first()?;
                from = rest;
                let fits = (257 - usize::from(count)).min(room);
                to[at..at + fits].fill(*byte);
                at += fits;
            }
        }
    }
    Some(())
}

/// A row of 8, 16 or 32 bits a point to bytes.
fn to_bytes(row: &[u8], depth: u16, to: &mut [u8]) {
    match depth {
        16 => {
            for (to, two) in to.iter_mut().zip(row.as_chunks::<2>().0) {
                *to = ((u32::from(u16::from_be_bytes(*two)) * 255 + 32_767) / 65_535) as u8;
            }
        }
        // Amounts of light, 1 being white.
        32 => {
            for (to, four) in to.iter_mut().zip(row.as_chunks::<4>().0) {
                *to = from_light(f32::from_be_bytes(*four));
            }
        }
        _ => to.copy_from_slice(row),
    }
}

/// An amount of light as a screen's colours count it.
fn from_light(light: f32) -> u8 {
    let light = light.clamp(0.0, 1.0);
    let shown = if light <= 0.003_130_8 {
        light * 12.92
    } else {
        1.055 * light.powf(1.0 / 2.4) - 0.055
    };
    (shown * 255.0).round() as u8
}

fn from_lab([l, a, b]: [u8; 3]) -> [u8; 3] {
    let y = (f32::from(l) / 2.55 + 16.0) / 116.0;
    let x = y + (f32::from(a) - 128.0) / 500.0;
    let z = y - (f32::from(b) - 128.0) / 200.0;
    let cube = |t: f32| {
        if t > 6.0 / 29.0 {
            t * t * t
        } else {
            (t - 4.0 / 29.0) * 108.0 / 841.0
        }
    };
    // In the light of paper (D50), to the light of a screen (D65).
    let (x, y, z) = (cube(x) * 0.964_22, cube(y), cube(z) * 0.825_21);
    [
        3.133_856 * x - 1.616_867 * y - 0.490_615 * z,
        -0.978_768 * x + 1.916_142 * y + 0.033_454 * z,
        0.071_945 * x - 0.228_991 * y + 1.405_243 * z,
    ]
    .map(from_light)
}

#[cfg(test)]
#[path = "psd_tests.rs"]
mod tests;
