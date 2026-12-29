use image::Rgb;

use super::*;

fn encoded(picture: &RgbImage, format: ImageFormat) -> Vec<u8> {
    let mut bytes = Vec::new();
    picture
        .write_to(&mut Cursor::new(&mut bytes), format)
        .unwrap();
    bytes
}

/// A JPEG with a note, as cameras write it, that it is to be turned.
fn jpeg_turned(picture: &RgbImage, turn: u16) -> Vec<u8> {
    let jpeg = encoded(picture, ImageFormat::Jpeg);
    let mut note = b"Exif\0\0II*\0".to_vec();
    note.extend(8u32.to_le_bytes());
    note.extend(1u16.to_le_bytes());
    note.extend(0x0112u16.to_le_bytes());
    note.extend(3u16.to_le_bytes());
    note.extend(1u32.to_le_bytes());
    note.extend(u32::from(turn).to_le_bytes());
    note.extend(0u32.to_le_bytes());
    let mut bytes = jpeg[..2].to_vec();
    bytes.extend([0xFF, 0xE1]);
    bytes.extend((note.len() as u16 + 2).to_be_bytes());
    bytes.extend(note);
    bytes.extend(&jpeg[2..]);
    bytes
}

#[test]
fn a_png_is_decoded_and_garbage_is_refused() {
    let mut picture = RgbImage::new(3, 2);
    picture.put_pixel(2, 1, Rgb([10, 20, 30]));
    let png = encoded(&picture, ImageFormat::Png);
    let back = decode(&png, "png").unwrap();
    assert_eq!((back.width(), back.height()), (3, 2));
    assert_eq!(back.get_pixel(2, 1).0, [10, 20, 30]);
    // The ending does not decide: the contents do.
    assert_eq!(decode(&png, "jpg").unwrap(), back);
    assert!(decode(b"not an image", "png").is_err());
    assert!(decode(&png[..png.len() / 2], "png").is_err());
    assert!(decode(b"", "png").is_err());
    assert!(decode(b"%PDF-1.7\n", "pdf").is_err());
}

#[test]
fn a_photo_taken_with_the_camera_on_its_side_comes_out_upright() {
    // Left half dark, right half light, wider than high.
    let picture = RgbImage::from_fn(
        64,
        32,
        |x, _| if x < 32 { Rgb([0; 3]) } else { Rgb([255; 3]) },
    );
    let plain = decode(&jpeg_turned(&picture, 1), "jpg").unwrap();
    assert_eq!((plain.width(), plain.height()), (64, 32));
    // "6": turn a quarter clockwise. What was left is now on top.
    let turned = decode(&jpeg_turned(&picture, 6), "jpg").unwrap();
    assert_eq!((turned.width(), turned.height()), (32, 64));
    assert!(turned.get_pixel(16, 8).0[0] < 60 && turned.get_pixel(16, 56).0[0] > 200);
    // "3": upside down. What was left is now right.
    let over = decode(&jpeg_turned(&picture, 3), "jpg").unwrap();
    assert!(over.get_pixel(8, 16).0[0] > 200 && over.get_pixel(56, 16).0[0] < 60);
}

#[test]
fn the_kind_of_a_file_is_told_by_its_first_bytes() {
    let boxed = |brands: &[&[u8; 4]]| {
        let mut bytes = ((8 + 4 + 4 * brands.len()) as u32).to_be_bytes().to_vec();
        bytes.extend(b"ftyp");
        bytes.extend(brands[0]);
        bytes.extend([0; 4]);
        for brand in &brands[1..] {
            bytes.extend(*brand);
        }
        bytes.extend([0; 16]);
        bytes
    };
    assert_eq!(kind(&boxed(&[b"avif", b"mif1", b"miaf"])), Kind::Avif);
    assert_eq!(kind(&boxed(&[b"mif1", b"avif"])), Kind::Avif);
    assert_eq!(kind(&boxed(&[b"heic", b"mif1"])), Kind::Heic);
    assert_eq!(kind(&boxed(&[b"mif1", b"heic"])), Kind::Heic);
    assert_eq!(kind(&boxed(&[b"crx ", b"isom"])), Kind::Other);
    assert_eq!(kind(b"%PDF-1.4\n%\xE2\xE3"), Kind::Pdf);
    assert_eq!(kind(b"\xEF\xBB\xBF%PDF-1.4"), Kind::Pdf);
    assert_eq!(kind(b"\x89PNG\r\n\x1a\n0000000000"), Kind::Other);
    assert_eq!(kind(b""), Kind::Other);
    // A picture that carries the words of a PDF's start is still a picture.
    assert_eq!(kind(b"\x89PNG\r\n\x1a\n%PDF-1.4 0000000"), Kind::Other);
}

#[test]
fn a_picture_that_decodes_to_more_than_the_memory_limit_is_refused() {
    // 20 000 by 20 000 pixels of four 16-bit numbers each.
    assert!(!READING.fits(20_000 * 20_000 * 8));
    assert!(READING.fits(6192 * 4128 * 3));
    assert!(READING.fits(1 << 30));
    assert!(!READING.fits((1 << 30) + 1));
}

#[test]
fn clear_parts_are_white_only_when_shown() {
    let clear = image::RgbaImage::from_pixel(2, 2, image::Rgba([10, 20, 30, 0]));
    let mut png = Vec::new();
    clear
        .write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
        .unwrap();
    let shown = decode_within(&png, "png", &SHOWING).unwrap();
    assert_eq!(shown.get_pixel(0, 0).0, [255, 255, 255]);
    let read = decode(&png, "png").unwrap();
    assert_eq!(read.get_pixel(0, 0).0, [10, 20, 30]);
}

#[test]
fn a_picture_wider_than_text_is_read_from_is_still_shown() {
    let wide = RgbImage::from_pixel(MAX_SIDE + 1, 1, Rgb([9, 9, 9]));
    let png = encoded(&wide, ImageFormat::Png);
    assert!(decode(&png, "png").is_err());
    let shown = decode_within(&png, "png", &SHOWING).unwrap();
    assert_eq!(shown.width(), MAX_SIDE + 1);
}
