//! The CenterSearch icon, drawn in code: an eye whose iris is a tape reel,
//! with its tape running out to the right, ones and zeros on it. Used for
//! the tray and the window.

type Color = [u8; 3];

/// Gives the color at a place, or nothing outside the icon.
type Drawing = fn(f32, f32) -> Option<Color>;

const BACK: Color = [0x1b, 0x4a, 0x85];
const DARK: Color = [0x12, 0x30, 0x5a];
const AMBER: Color = [0xf5, 0xb9, 0x42];
const WHITE: Color = [0xff, 0xff, 0xff];

/// From this size on the reel shows its holes and the tape reads 101.
const FULL_FROM: u32 = 28;
/// From this size on the tape reads 10; below it is plain.
const DIGITS_FROM: u32 = 24;

/// Places looked at along each side of a pixel, for soft edges.
const SAMPLES: u32 = 8;

/// The icon as `size` by `size` pixels, four bytes each (red, green, blue,
/// opacity), row by row from the top. Small sizes leave out what cannot be
/// seen there.
pub fn pixels(size: u32) -> Vec<u8> {
    // The full drawing lies on a grid of 64, the small ones on one of 16.
    let (draw, grid): (Drawing, f32) = if size >= FULL_FROM {
        (full, 64.0)
    } else if size >= DIGITS_FROM {
        (medium, 16.0)
    } else {
        (small, 16.0)
    };
    let step = grid / (size * SAMPLES) as f32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let mut sum = [0u32; 3];
            let mut hits = 0;
            for sy in 0..SAMPLES {
                for sx in 0..SAMPLES {
                    let u = ((x * SAMPLES + sx) as f32 + 0.5) * step;
                    let v = ((y * SAMPLES + sy) as f32 + 0.5) * step;
                    if let Some(color) = draw(u, v) {
                        hits += 1;
                        for (s, c) in sum.iter_mut().zip(color) {
                            *s += u32::from(c);
                        }
                    }
                }
            }
            let all = SAMPLES * SAMPLES;
            out.extend(sum.map(|s| (s / hits.max(1)) as u8));
            out.push((hits * 255 / all) as u8);
        }
    }
    out
}

/// The whole drawing, the topmost shape first.
fn full(x: f32, y: f32) -> Option<Color> {
    if !in_box(x, y, 0.0, 0.0, 64.0, 64.0, 14.0) {
        return None;
    }
    // Two units wide, so each line is a whole pixel at 32.
    let digit = one(x - 49.0, y - 40.0, 8.0, 2.0)
        || zero(x - 55.0, y - 40.0, 6.0, 8.0, 2.0)
        || one(x - 61.0, y - 40.0, 8.0, 2.0);
    let hole = [(32.0, 23.0), (38.93, 35.0), (25.07, 35.0)]
        .iter()
        .any(|&(cx, cy)| in_circle(x, y, cx, cy, 3.3));
    Some(if digit {
        DARK
    } else if in_circle(x, y, 32.0, 31.0, 2.64) {
        AMBER
    } else if hole {
        WHITE
    } else if in_circle(x, y, 32.0, 31.0, 15.0) {
        DARK
    } else if x >= 32.0 && (34.0..46.0).contains(&y) {
        AMBER
    } else if in_eye(x, y, 4.0, 60.0, 31.0, 34.0) {
        WHITE
    } else {
        BACK
    })
}

/// For 24 to 27 pixels: a reel without holes, a tape with 10 whose lines are
/// a whole pixel at 24.
fn medium(x: f32, y: f32) -> Option<Color> {
    let line = 16.0 / 24.0;
    let digit = one(x - 18.5 * line, y - 10.0, 4.0 * line, line)
        || zero(x - 21.5 * line, y - 10.0, 3.0 * line, 4.0 * line, line);
    if digit {
        return Some(DARK);
    }
    simple(x, y, 7.4, 8.0, 12.0)
}

/// Below 24 pixels: a reel without holes, a plain tape.
fn small(x: f32, y: f32) -> Option<Color> {
    simple(x, y, 8.0, 9.0, 12.0)
}

/// The eye with its reel's middle at `reel_x` and the tape from `top` to
/// `bottom`.
fn simple(x: f32, y: f32, reel_x: f32, top: f32, bottom: f32) -> Option<Color> {
    if !in_box(x, y, 0.0, 0.0, 16.0, 16.0, 3.5) {
        return None;
    }
    Some(if in_circle(x, y, reel_x, 8.0, 1.4) {
        AMBER
    } else if in_circle(x, y, reel_x, 8.0, 3.8) {
        DARK
    } else if x >= reel_x && (top..bottom).contains(&y) {
        AMBER
    } else if in_eye(x, y, 0.6, 15.4, 8.0, 10.4) {
        WHITE
    } else {
        BACK
    })
}

fn in_circle(x: f32, y: f32, cx: f32, cy: f32, radius: f32) -> bool {
    (x - cx).hypot(y - cy) <= radius
}

/// A box with rounded corners.
fn in_box(x: f32, y: f32, left: f32, top: f32, width: f32, height: f32, radius: f32) -> bool {
    let dx = (x - left - width / 2.0).abs() - (width / 2.0 - radius);
    let dy = (y - top - height / 2.0).abs() - (height / 2.0 - radius);
    dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) <= radius
}

/// Between two curves that meet at `left` and `right`, each at most half of
/// `bend` away from the line between them.
fn in_eye(x: f32, y: f32, left: f32, right: f32, middle: f32, bend: f32) -> bool {
    let t = (x - left) / (right - left);
    (0.0..=1.0).contains(&t) && (y - middle).abs() <= 2.0 * t * (1.0 - t) * bend
}

/// The digit 1 around the place 0, 0: a bar.
fn one(x: f32, y: f32, height: f32, line: f32) -> bool {
    in_box(x, y, -line / 2.0, -height / 2.0, line, height, line / 4.0)
}

/// The digit 0 around the place 0, 0: a tall ring.
fn zero(x: f32, y: f32, width: f32, height: f32, line: f32) -> bool {
    let ring = |inset: f32| {
        let (half, tall) = (width / 2.0 - inset, height / 2.0 - inset);
        in_box(x, y, -half, -tall, half * 2.0, tall * 2.0, half)
    };
    ring(0.0) && !ring(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The color and opacity at a place given in 64ths of the icon.
    fn at(size: u32, x: f32, y: f32) -> [u8; 4] {
        let p = pixels(size);
        assert_eq!(p.len(), (size * size * 4) as usize);
        let place = |v: f32| (v / 64.0 * size as f32) as usize;
        let i = (place(y) * size as usize + place(x)) * 4;
        [p[i], p[i + 1], p[i + 2], p[i + 3]]
    }

    fn solid(c: Color) -> [u8; 4] {
        [c[0], c[1], c[2], 255]
    }

    #[test]
    fn every_size_shows_an_eye_with_a_reel_and_its_tape() {
        for size in [16, 20, 24, 32, 40, 48, 64, 256] {
            assert_eq!(at(size, 0.0, 0.0)[3], 0, "{size}: corner is see-through");
            assert_eq!(at(size, 32.0, 6.0), solid(BACK), "{size}: background");
            assert_eq!(
                at(size, 12.0, 31.0),
                solid(WHITE),
                "{size}: white of the eye"
            );
            // The dark ring of the reel, above and below its middle.
            let ring = if size < DIGITS_FROM { 22.0 } else { 23.0 };
            assert_ne!(at(size, 32.0, ring), solid(BACK), "{size}: reel");
        }
        assert_eq!(at(64, 32.5, 31.5), solid(AMBER), "hub");
        assert_eq!(at(64, 32.5, 23.5), solid(WHITE), "hole of the reel");
        assert_eq!(at(64, 40.0, 26.0), solid(DARK), "reel");
        assert_eq!(at(16, 62.0, 41.0), solid(AMBER), "tape at the edge");
    }

    #[test]
    fn the_tape_holds_digits_only_where_they_can_be_read() {
        // The dark parts of the tape right of the reel.
        let dark = |size: u32| {
            let p = pixels(size);
            let place = |v: f32| (v / 64.0 * size as f32).round() as u32;
            (place(35.0)..place(45.0))
                .flat_map(|y| (place(48.0)..size).map(move |x| (x, y)))
                .filter(|(x, y)| {
                    p[((y * size + x) * 4 + 2) as usize] >= p[((y * size + x) * 4) as usize]
                })
                .count()
        };
        assert_eq!(dark(16), 0, "a plain tape at 16");
        assert_eq!(dark(20), 0, "a plain tape at 20");
        assert!(dark(24) > 0, "digits at 24");
        assert!(dark(64) > 0, "digits at 64");
        // One, zero, one.
        assert_eq!(at(64, 49.0, 39.0), solid(DARK), "the first one");
        assert_eq!(at(64, 55.0, 40.0), solid(AMBER), "the middle of the zero");
        assert_eq!(at(64, 61.0, 39.0), solid(DARK), "the second one");
    }
}
