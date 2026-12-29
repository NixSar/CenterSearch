//! HEIC and AVIF pictures: both are the same kind of file around a
//! different way of packing the picture.

use image::{RgbImage, RgbaImage};

use crate::decode::{Limits, over_white};

/// Decodes the file's main picture, turned and cut the way the file says.
pub fn decode(bytes: &[u8], limits: &Limits) -> Result<RgbImage, String> {
    let mut options = heifer::Options::default();
    options.max_pixels = u64::from(limits.side) * u64::from(limits.side);
    options.max_memory_bytes = limits.bytes;
    let picture = heifer::decode_srgb_rgba8(bytes, &options)
        .map_err(|_| "The image is damaged, too large or of a kind that is not read.")?;
    if picture.width > limits.side || picture.height > limits.side {
        return Err("The image is too large.".into());
    }
    if limits.white {
        return RgbaImage::from_raw(picture.width, picture.height, picture.data)
            .map(|picture| over_white(&picture))
            .ok_or_else(|| "The image could not be read.".into());
    }
    let rgb: Vec<u8> = picture
        .data
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[0], pixel[1], pixel[2]])
        .collect();
    RgbImage::from_raw(picture.width, picture.height, rgb)
        .ok_or_else(|| "The image could not be read.".into())
}
