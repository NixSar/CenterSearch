//! Camera RAW files. A camera puts its own finished JPEG of the photo
//! inside the RAW file; that JPEG is what is read. The sensor's data is
//! not developed.

use image::metadata::Orientation;
use image::{ImageFormat, RgbImage};

use crate::decode::{Limits, common_with_turn, turned};

/// Places in the file looked at as the start of a JPEG, at most.
const MAX_STARTS: usize = 4096;
/// The largest JPEGs tried, at most, when one does not decode.
const MAX_TRIES: usize = 4;
/// Parts of a JPEG's header looked through for its size, at most.
const MAX_PARTS: usize = 256;

/// The largest JPEG inside the file that decodes, turned the way the
/// photo was taken.
pub fn decode_within(bytes: &[u8], limits: &Limits) -> Result<RgbImage, String> {
    // Every JPEG starts with these three bytes; so does much else, and
    // only a start with a readable header counts.
    let mut found: Vec<(u64, usize)> = bytes
        .windows(3)
        .enumerate()
        .filter(|(_, w)| *w == [0xFF, 0xD8, 0xFF])
        .take(MAX_STARTS)
        .filter_map(|(at, _)| {
            let (width, height) = jpeg_size(&bytes[at..])?;
            (width <= limits.side && height <= limits.side)
                .then_some((u64::from(width) * u64::from(height), at))
        })
        .collect();
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    for (_, at) in found.into_iter().take(MAX_TRIES) {
        if let Ok((picture, turn)) = common_with_turn(&bytes[at..], Some(ImageFormat::Jpeg), limits)
        {
            let turn = match turn {
                Orientation::NoTransforms => file_turn(bytes).unwrap_or(turn),
                own => own,
            };
            return Ok(turned(picture, turn));
        }
    }
    Err("The RAW file contains no picture that can be read.".into())
}

/// The width and height a JPEG's header gives, read without decoding or
/// copying anything; none when the bytes are no JPEG.
pub fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(..2)? != [0xFF, 0xD8] {
        return None;
    }
    let mut at = 2;
    // A header has a few dozen parts at most.
    for _ in 0..MAX_PARTS {
        let part = bytes.get(at..at + 4)?;
        if part[0] != 0xFF {
            return None;
        }
        let length = usize::from(u16::from_be_bytes([part[2], part[3]]));
        match part[1] {
            // The parts that say how the picture is packed carry its size.
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                let size = bytes.get(at + 5..at + 9)?;
                let height = u32::from(u16::from_be_bytes([size[0], size[1]]));
                let width = u32::from(u16::from_be_bytes([size[2], size[3]]));
                return (width > 0 && height > 0).then_some((width, height));
            }
            // The picture's data or the file's end before any size.
            0xD8..=0xDA | 0x00 | 0xFF => return None,
            _ if length < 2 => return None,
            _ => at = at.checked_add(2 + length)?,
        }
    }
    None
}

/// The turn a RAW file built like a TIFF records for its photo: the
/// "orientation" entry of its first list of entries.
pub fn file_turn(bytes: &[u8]) -> Option<Orientation> {
    let little = match bytes.get(..2)? {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let two: [u8; 2] = bytes.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(two)
        } else {
            u16::from_be_bytes(two)
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let four: [u8; 4] = bytes.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(four)
        } else {
            u32::from_be_bytes(four)
        })
    };
    let list = u32_at(4)? as usize;
    let entries = usize::from(u16_at(list)?);
    for i in 0..entries {
        let entry = list.checked_add(2 + 12 * i)?;
        // Entry 0x0112 of type 3 (a 16-bit number) is the orientation.
        if u16_at(entry)? == 0x0112 && u16_at(entry + 2)? == 3 {
            return Orientation::from_exif(u8::try_from(u16_at(entry + 8)?).ok()?);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    use image::Rgb;

    fn decode(bytes: &[u8]) -> Result<RgbImage, String> {
        decode_within(bytes, &crate::decode::READING)
    }

    fn jpeg(width: u32, height: u32, colour: [u8; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        RgbImage::from_pixel(width, height, Rgb(colour))
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Jpeg)
            .unwrap();
        bytes
    }

    /// A TIFF-like start whose one entry says the photo is turned.
    fn start(turn: u16) -> Vec<u8> {
        let mut bytes = b"II*\0".to_vec();
        bytes.extend(8u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes());
        bytes.extend(0x0112u16.to_le_bytes());
        bytes.extend(3u16.to_le_bytes());
        bytes.extend(1u32.to_le_bytes());
        bytes.extend(u32::from(turn).to_le_bytes());
        bytes.extend(0u32.to_le_bytes());
        bytes
    }

    #[test]
    fn the_largest_jpeg_inside_is_the_picture() {
        let mut file = start(1);
        file.extend(jpeg(16, 8, [200, 0, 0]));
        file.extend([0xFF, 0xD8, 0xFF, 0x00, 0x12, 0x34]);
        file.extend(jpeg(64, 32, [0, 0, 200]));
        file.extend(vec![7u8; 100]);
        let picture = decode(&file).unwrap();
        assert_eq!((picture.width(), picture.height()), (64, 32));
        assert!(picture.get_pixel(5, 5).0[2] > 150, "the blue one");
    }

    #[test]
    fn the_picture_is_turned_as_the_file_records() {
        let mut file = start(6);
        file.extend(jpeg(64, 32, [0, 0, 200]));
        let picture = decode(&file).unwrap();
        assert_eq!((picture.width(), picture.height()), (32, 64));
        assert_eq!(file_turn(&start(6)), Some(Orientation::Rotate90));
        assert_eq!(file_turn(b"IIxx"), None);
        assert_eq!(file_turn(b"FUJIFILM"), None);
    }

    #[test]
    fn a_jpegs_size_is_read_from_its_header_alone() {
        assert_eq!(jpeg_size(&jpeg(64, 32, [0, 0, 200])), Some((64, 32)));
        assert_eq!(jpeg_size(&jpeg(64, 32, [0, 0, 200])[..200]), Some((64, 32)));
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xD8, 0xFF, 0xD8]), None);
        assert_eq!(jpeg_size(&[0xFF, 0xD8, 0xFF, 0xE1, 0xFF, 0xFF]), None);
        assert_eq!(
            jpeg_size(&[0xFF, 0xD8, 0xFF, 0xC0, 0, 17, 8, 0, 0, 0, 9]),
            None
        );
        assert_eq!(jpeg_size(b"II*\0"), None);
        assert_eq!(jpeg_size(&[]), None);
    }

    #[test]
    fn a_file_without_a_jpeg_is_refused() {
        assert!(decode(&start(1)).is_err());
        assert!(decode(&[0xFF, 0xD8, 0xFF]).is_err());
        assert!(decode(b"").is_err());
    }
}
