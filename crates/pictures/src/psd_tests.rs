use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};

use super::*;
use crate::decode::{READING, SHOWING};

/// A file of this colour mode and depth. `planes`: each its rows.
struct Made {
    mode: u16,
    depth: u16,
    width: u32,
    planes: Vec<Vec<Vec<u8>>>,
    colors: Vec<u8>,
    resources: Vec<u8>,
    packing: u16,
}

fn made(mode: u16, depth: u16, width: u32, planes: &[&[&[u8]]]) -> Made {
    let plane = |rows: &&[&[u8]]| rows.iter().map(|row| row.to_vec()).collect();
    Made {
        mode,
        depth,
        width,
        planes: planes.iter().map(plane).collect(),
        colors: Vec::new(),
        resources: Vec::new(),
        packing: 0,
    }
}

impl Made {
    fn packed(mut self) -> Self {
        self.packing = 1;
        self
    }

    fn with(mut self, number: u16, contents: &[u8]) -> Self {
        let r = &mut self.resources;
        r.extend(b"8BIM");
        r.extend(number.to_be_bytes());
        // A name of three letters.
        r.extend([3, b'a', b'b', b'c']);
        r.extend((contents.len() as u32).to_be_bytes());
        r.extend(contents);
        if contents.len() % 2 == 1 {
            r.push(0);
        }
        self
    }

    /// The file up to the finished picture.
    fn start(&self) -> Vec<u8> {
        let mut file = b"8BPS\0\x01\0\0\0\0\0\0".to_vec();
        file.extend((self.planes.len() as u16).to_be_bytes());
        file.extend((self.planes[0].len() as u32).to_be_bytes());
        file.extend(self.width.to_be_bytes());
        file.extend(self.depth.to_be_bytes());
        file.extend(self.mode.to_be_bytes());
        for part in [&self.colors, &self.resources, &vec![0xEE; 1000]] {
            file.extend((part.len() as u32).to_be_bytes());
            file.extend(part);
        }
        file
    }

    fn file(&self) -> Vec<u8> {
        let mut file = self.start();
        file.extend(self.packing.to_be_bytes());
        let rows = self.planes.iter().flatten();
        if self.packing == 1 {
            let rows: Vec<Vec<u8>> = rows.map(|row| pack(row)).collect();
            for row in &rows {
                file.extend((row.len() as u16).to_be_bytes());
            }
            file.extend(rows.concat());
        } else {
            rows.for_each(|row| file.extend(row));
        }
        file
    }

    fn decoded(&self) -> Result<RgbImage, String> {
        decode(Cursor::new(self.file()), &SHOWING)
    }

    fn pixels(&self) -> Vec<[u8; 3]> {
        self.decoded().unwrap().pixels().map(|p| p.0).collect()
    }
}

/// Repeats where bytes repeat, with a count that means nothing before.
fn pack(row: &[u8]) -> Vec<u8> {
    let mut packed = vec![128];
    for same in row.chunk_by(|a, b| a == b) {
        for part in same.chunks(128) {
            match part.len() {
                1 => packed.extend([0, part[0]]),
                n => packed.extend([(257 - n) as u8, part[0]]),
            }
        }
    }
    packed
}

fn small_picture(color: [u8; 3]) -> Vec<u8> {
    let mut contents = 1u32.to_be_bytes().to_vec();
    contents.extend([0; 24]);
    RgbImage::from_pixel(16, 8, Rgb(color))
        .write_with_encoder(JpegEncoder::new_with_quality(&mut contents, 95))
        .unwrap();
    contents
}

fn near(seen: [u8; 3], expected: [u8; 3], off: u8) {
    let ok = seen.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= off);
    assert!(ok, "{seen:?}, not {expected:?}");
}

#[test]
fn colours_of_8_bits_plain_and_packed() {
    let rgb: &[&[&[u8]]] = &[
        &[&[1, 2], &[3, 3]],
        &[&[10, 20], &[30, 30]],
        &[&[100, 110], &[120, 120]],
        // A plane beside the colours: clearness or a selection.
        &[&[0, 0], &[0, 0]],
    ];
    let expected = [[1, 10, 100], [2, 20, 110], [3, 30, 120], [3, 30, 120]];
    assert_eq!(made(3, 8, 2, rgb).pixels(), expected);
    assert_eq!(made(3, 8, 2, rgb).packed().pixels(), expected);
}

#[test]
fn a_long_row_is_unpacked() {
    let mut row = vec![7u8; 300];
    row.extend((0..200).map(|i| i as u8));
    let picture = made(1, 8, 500, &[&[&row]]).packed().pixels();
    let seen: Vec<u8> = picture.iter().map(|p| p[0]).collect();
    assert_eq!(seen, row);
    // As they are, with their count.
    let mut to = [0; 5];
    assert_eq!(unpack(&[2, 1, 2, 3, 255, 9], &mut to), Some(()));
    assert_eq!(to, [1, 2, 3, 9, 9]);
}

#[test]
fn black_and_white_grey_and_two_inks() {
    let bits = made(0, 1, 10, &[&[&[0b1010_0000, 0b0100_0000]]]).pixels();
    let dark: Vec<usize> = (0..10).filter(|x| bits[*x] == [0; 3]).collect();
    assert_eq!(dark, [0, 2, 9]);
    assert_eq!(bits[1], [255; 3]);
    for mode in [1, 8] {
        let mut grey = made(mode, 8, 2, &[&[&[0, 77]]]);
        grey.colors = vec![9; 500];
        assert_eq!(grey.pixels(), [[0; 3], [77; 3]]);
    }
}

#[test]
fn a_table_of_colours() {
    let mut file = made(2, 8, 2, &[&[&[0, 255]]]);
    file.colors = (0..768).map(|i| (i / 3) as u8).collect();
    assert_eq!(file.pixels(), [[0, 85, 170], [85, 170, 255]]);
    // The colour of its clear parts is on white.
    file = file.with(CLEAR_COLOR, &[0, 255]);
    assert_eq!(file.pixels(), [[0, 85, 170], [255; 3]]);
    file.colors.truncate(700);
    assert_eq!(file.decoded(), Err(DAMAGED.into()));
}

#[test]
fn colours_of_16_and_32_bits() {
    let [a, b] = [0x8000u16.to_be_bytes(), 0xFFFFu16.to_be_bytes()];
    let row = [a, b].concat();
    let file = made(3, 16, 2, &[&[&row], &[&row], &[&row]]).packed();
    assert_eq!(file.pixels(), [[128; 3], [255; 3]]);
    let light = [0.0f32, 0.214, 1.0, 40.0, f32::NAN, -1.0];
    let row = light.map(f32::to_be_bytes).concat();
    let file = made(3, 32, 6, &[&[&row], &[&row], &[&row]]).pixels();
    near(file[1], [127; 3], 1);
    assert_eq!([file[0], file[2], file[3]], [[0; 3], [255; 3], [255; 3]]);
    assert_eq!([file[4], file[5]], [[0; 3]; 2]);
}

#[test]
fn inks_are_kept_the_other_way_round() {
    // No ink; all black; cyan; half black.
    let file = made(
        4,
        8,
        4,
        &[
            &[&[255, 255, 0, 255]],
            &[&[255, 255, 255, 255]],
            &[&[255, 255, 255, 255]],
            &[&[255, 0, 255, 128]],
        ],
    );
    assert_eq!(file.pixels(), [[255; 3], [0; 3], [0, 255, 255], [128; 3]]);
}

#[test]
fn lab_colours() {
    // White, middle grey, black, and the red of a screen.
    let file = made(
        9,
        8,
        4,
        &[
            &[&[255, 137, 0, 138]],
            &[&[128, 128, 128, 209]],
            &[&[128, 128, 128, 198]],
        ],
    );
    let seen = file.pixels();
    near(seen[0], [255; 3], 1);
    near(seen[1], [128; 3], 1);
    near(seen[2], [0; 3], 1);
    near(seen[3], [255, 0, 0], 6);
}

#[test]
fn without_the_finished_picture_the_small_one_is_shown() {
    let blank: &[&[&[u8]]] = &[&[&[255; 40]], &[&[255; 40]], &[&[255; 40]]];
    let no = [0, 0, 0, 1, 0, 0, 0];
    let file = made(3, 8, 40, blank)
        .with(1005, &[1, 2, 3])
        .with(VERSION_INFO, &no)
        .with(SMALL_PICTURE, &small_picture([200, 30, 30]));
    let small = file.decoded().unwrap();
    assert_eq!(small.dimensions(), (16, 8));
    near(small.get_pixel(5, 5).0, [200, 30, 30], 4);
    // Not at all, and with nothing after the layers.
    let none = made(3, 8, 40, blank).with(VERSION_INFO, &no);
    assert_eq!(none.decoded(), Err(NO_PICTURE.into()));
    let cut = decode(Cursor::new(made(3, 8, 40, blank).start()), &SHOWING);
    assert_eq!(cut, Err(NO_PICTURE.into()));
    // With both, the finished one.
    let both = made(3, 8, 40, blank)
        .with(VERSION_INFO, &[0, 0, 0, 1, 1, 0])
        .with(SMALL_PICTURE, &small_picture([200, 30, 30]));
    assert_eq!(both.decoded().unwrap().dimensions(), (40, 1));
}

#[test]
fn a_file_of_nothing_but_small_parts_is_read_at_once() {
    let mut zeros = made(1, 8, 1, &[&[&[7]]]);
    zeros.resources = vec![0; 12_000_000];
    let mut many = made(1, 8, 1, &[&[&[7]]]);
    many.resources = b"8BIM\x04\0\0\0\0\0\0\0".repeat(1_000_000);
    let since = std::time::Instant::now();
    for file in [zeros, many] {
        assert_eq!(file.pixels(), [[7; 3]]);
    }
    assert!(since.elapsed().as_secs() < 5, "{:?}", since.elapsed());
}

#[test]
fn damaged_files_and_kinds_that_are_not_read_say_so() {
    let whole = made(3, 8, 3, &[&[&[1, 2, 3]], &[&[4, 5, 6]], &[&[7, 8, 9]]]);
    for file in [whole.file(), whole.packed().file()] {
        // Cut anywhere, it never shows something else.
        for length in 0..file.len() {
            let cut = decode(Cursor::new(&file[..length]), &SHOWING);
            assert!(cut.is_err(), "{length}");
        }
        // Any one byte changed: no more than an error.
        for at in 0..file.len() {
            for byte in [0, 0x7F, 0xFF] {
                let mut other = file.clone();
                other[at] = byte;
                let _ = decode(Cursor::new(other), &SHOWING);
            }
        }
    }
    // Told to be large, with nothing to fill it.
    let mut large = made(3, 8, 1, &[&[&[1]], &[&[2]], &[&[3]]]);
    large.width = MAX_SIDE;
    assert_eq!(large.decoded(), Err(DAMAGED.into()));
    let mut packing = made(1, 8, 1, &[&[&[1]]]);
    packing.packing = 2;
    assert_eq!(packing.decoded(), Err(NOT_SUPPORTED.into()));
    assert_eq!(
        made(7, 8, 1, &[&[&[1]]]).decoded(),
        Err(NOT_SUPPORTED.into())
    );
    let wide = made(1, 8, READING.side + 1, &[&[&[1; 20_001]]]).file();
    assert!(decode(Cursor::new(wide), &READING).is_err());
}
