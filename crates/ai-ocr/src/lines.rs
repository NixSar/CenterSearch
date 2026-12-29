//! Finding the text lines of an image: the picture as the text-line model
//! wants it, the model's map of text areas as rectangles (straight or at
//! an angle), and a rectangle cut out of the picture and turned upright.

use image::RgbImage;

use crate::sys::ncnn::Tensor;

/// The longest side the text-line model gets, in pixels.
pub const MODEL_SIDE: u32 = 960;
/// A map value above this is text.
const TEXT: f32 = 0.3;
/// An area whose mean map value is below this is left out.
const AREA_SURE: f32 = 0.6;
/// The most lines taken from one picture.
pub const MAX_LINES: usize = 1000;
/// How far a found area is widened: the model marks less than the letters.
const WIDEN: f32 = 1.5;
/// An area this many times as tall as wide is a line that runs up or
/// down; less tall, it is one or two upright characters.
const TURNED: f32 = 1.5;
/// A picture over this many times as tall as wide is looked at in parts:
/// made small as a whole, its letters would be lost.
const TALL: u32 = 3;

/// One text line: a rectangle that may be turned.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub center: (f32, f32),
    /// Along the text, and across it.
    pub size: (f32, f32),
    /// The text's direction, in radians, clockwise on screen; between a
    /// quarter turn left and a quarter turn right.
    pub angle: f32,
}

impl Line {
    /// Whether a place in the picture lies in the line.
    fn holds(&self, (x, y): (f32, f32)) -> bool {
        let (sin, cos) = self.angle.sin_cos();
        let (dx, dy) = (x - self.center.0, y - self.center.1);
        (dx * cos + dy * sin).abs() <= self.size.0 / 2.0
            && (-dx * sin + dy * cos).abs() <= self.size.1 / 2.0
    }

    /// The same area with the text along it, by its shape.
    fn along_the_text(mut self) -> Line {
        if self.size.1 >= self.size.0 * TURNED {
            self.size = (self.size.1, self.size.0);
            self.angle += std::f32::consts::FRAC_PI_2;
            if self.angle > std::f32::consts::FRAC_PI_2 {
                self.angle -= std::f32::consts::PI;
            }
        }
        self
    }

    /// The four corners.
    fn corners(&self) -> [(f32, f32); 4] {
        let (sin, cos) = self.angle.sin_cos();
        let (w, h) = (self.size.0 / 2.0, self.size.1 / 2.0);
        [(-w, -h), (w, -h), (w, h), (-w, h)].map(|(x, y)| {
            (
                self.center.0 + x * cos - y * sin,
                self.center.1 + x * sin + y * cos,
            )
        })
    }

    /// The upright rectangle around the line: left, top, right, bottom.
    pub fn bounds(&self) -> (f32, f32, f32, f32) {
        let c = self.corners();
        let fold = |f: fn(f32, f32) -> f32, pick: fn(&(f32, f32)) -> f32| {
            c.iter().map(pick).fold(pick(&c[0]), f)
        };
        (
            fold(f32::min, |p| p.0),
            fold(f32::min, |p| p.1),
            fold(f32::max, |p| p.0),
            fold(f32::max, |p| p.1),
        )
    }
}

/// The size the picture is brought to for the model: no side over
/// [`MODEL_SIDE`], both sides a multiple of 32.
pub fn model_size(width: u32, height: u32) -> (u32, u32) {
    let scale = (MODEL_SIDE as f32 / width.max(height) as f32).min(1.0);
    let fit = |side: u32| (((side as f32 * scale / 32.0).round() as u32).max(1)) * 32;
    (fit(width), fit(height))
}

/// The parts a picture is looked at in, from top to bottom: each one's top
/// and height. One is the whole picture; the parts of a very tall one
/// overlap by a quarter, so a line cut by one's edge is whole in the next.
pub fn parts(width: u32, height: u32) -> Vec<(u32, u32)> {
    if height <= MODEL_SIDE || height / TALL <= width {
        return vec![(0, height)];
    }
    let part = (width * 2).max(MODEL_SIDE);
    let mut parts = Vec::new();
    let mut top = 0;
    while top + part < height {
        parts.push((top, part));
        top += part - part / 4;
    }
    parts.push((height - part, part));
    parts
}

/// The lines found in the parts of a picture `height` high, as lines of the
/// picture. What lies at a part's edge may be cut by it: it is left to the
/// next part, unless that has no more of it. A line that two parts found is
/// taken once. `found` holds each part's top, height and lines.
pub fn join(found: Vec<(u32, u32, Vec<Line>)>, height: u32) -> Vec<Line> {
    let places: Vec<(f32, f32)> = found
        .iter()
        .map(|(top, part, _)| (*top as f32, (top + part) as f32))
        .collect();
    let mut lines: Vec<(usize, bool, Line)> = Vec::new();
    for (n, (top, part, inside)) in found.into_iter().enumerate() {
        let edge = (part / 16) as f32;
        let (first, last) = places[n];
        let above = n.checked_sub(1).map(|n| places[n]);
        let below = places.get(n + 1);
        for mut line in inside {
            line.center.1 += top as f32;
            let (_, up, _, down) = line.bounds();
            let cut_above = top > 0 && up <= first + edge;
            let cut_below = top + part < height && down >= last - edge;
            let whole_above = above.is_some_and(|(_, end)| down < end - edge);
            let whole_below = below.is_some_and(|(start, _)| up > start + edge);
            if cut_above && whole_above || cut_below && whole_below {
                continue;
            }
            lines.push((n, cut_above || cut_below, line));
        }
    }
    lines.sort_by_key(|(_, cut, _)| *cut);
    let mut taken: Vec<(usize, Line)> = Vec::new();
    for (n, _, line) in lines {
        let twice = taken
            .iter()
            .any(|(m, other)| *m != n && (other.holds(line.center) || line.holds(other.center)));
        if !twice {
            taken.push((n, line));
        }
    }
    taken.truncate(MAX_LINES);
    taken.into_iter().map(|(_, line)| line).collect()
}

/// The picture as the model's input: resized, in blue, green, red planes.
pub fn input(picture: &RgbImage) -> Tensor {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const SPREAD: [f32; 3] = [0.229, 0.224, 0.225];
    let (width, height) = model_size(picture.width(), picture.height());
    // A picture much larger than the model's is first made smaller the
    // fast way, to at least twice the model's size.
    let halved;
    let from = if picture.width() >= width * 4 && picture.height() >= height * 4 {
        halved = image::imageops::thumbnail(picture, width * 2, height * 2);
        &halved
    } else {
        picture
    };
    let step = (
        from.width() as f32 / width as f32,
        from.height() as f32 / height as f32,
    );
    let plane = (width * height) as usize;
    let mut data = vec![0.0f32; plane * 3];
    for y in 0..height {
        for x in 0..width {
            let at = (
                (x as f32 + 0.5) * step.0 - 0.5,
                (y as f32 + 0.5) * step.1 - 0.5,
            );
            let [r, g, b] = sample(from, at.0, at.1);
            let i = (y * width + x) as usize;
            for (channel, value) in [b, g, r].into_iter().enumerate() {
                data[channel * plane + i] = (value / 255.0 - MEAN[channel]) / SPREAD[channel];
            }
        }
    }
    Tensor {
        width: width as usize,
        height: height as usize,
        channels: 3,
        data,
    }
}

/// The text lines in the model's map (one value per pixel, 0 to 1), in the
/// picture's own pixels. `picture` is the picture's width and height.
pub fn find(map: &Tensor, picture: (u32, u32)) -> Vec<Line> {
    let (w, h) = (map.width, map.height);
    if w == 0 || h == 0 || map.data.len() < w * h {
        return Vec::new();
    }
    let scale = (picture.0 as f32 / w as f32, picture.1 as f32 / h as f32);
    let mut seen = vec![false; w * h];
    let mut lines = Vec::new();
    for start in 0..w * h {
        if seen[start] || map.data[start] <= TEXT {
            continue;
        }
        // One connected area: its pixels, by walking to the neighbours.
        let (mut area, mut todo, mut sum) = (Vec::new(), vec![start], 0.0f32);
        seen[start] = true;
        while let Some(at) = todo.pop() {
            let (x, y) = ((at % w) as i32, (at / w) as i32);
            area.push((x as f32, y as f32));
            sum += map.data[at];
            for (dx, dy) in [
                (-1, 0),
                (1, 0),
                (0, -1),
                (0, 1),
                (-1, -1),
                (1, -1),
                (-1, 1),
                (1, 1),
            ] {
                let (nx, ny) = (x + dx, y + dy);
                if nx < 0 || ny < 0 || nx >= w as i32 || ny >= h as i32 {
                    continue;
                }
                let next = ny as usize * w + nx as usize;
                if !seen[next] && map.data[next] > TEXT {
                    seen[next] = true;
                    todo.push(next);
                }
            }
        }
        if area.len() < 9 || sum / (area.len() as f32) < AREA_SURE {
            continue;
        }
        let mut line = smallest_rectangle(&hull(area));
        // Widened by the same share of its area on every side.
        let grow = line.size.0 * line.size.1 * WIDEN / (2.0 * (line.size.0 + line.size.1));
        line.size = (line.size.0 + 2.0 * grow, line.size.1 + 2.0 * grow);
        if line.size.0.min(line.size.1) < 3.0 {
            continue;
        }
        let mut line = line.along_the_text();
        // Back to the picture's pixels. The picture may have been squeezed
        // more one way than the other, which turns and stretches a line.
        let (sin, cos) = line.angle.sin_cos();
        let along = (cos * scale.0, sin * scale.1);
        let across = (-sin * scale.0, cos * scale.1);
        line.center = (
            (line.center.0 + 0.5) * scale.0,
            (line.center.1 + 0.5) * scale.1,
        );
        line.size = (
            line.size.0 * along.0.hypot(along.1),
            line.size.1 * across.0.hypot(across.1),
        );
        line.angle = along.1.atan2(along.0);
        lines.push(line);
        if lines.len() == MAX_LINES {
            break;
        }
    }
    lines
}

/// The outline of a set of points with no dents, counter-clockwise.
fn hull(mut points: Vec<(f32, f32)>) -> Vec<(f32, f32)> {
    points.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    points.dedup();
    if points.len() < 3 {
        return points;
    }
    let turn = |o: (f32, f32), a: (f32, f32), b: (f32, f32)| {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    };
    let mut out: Vec<(f32, f32)> = Vec::new();
    for pass in 0..2 {
        let start = out.len();
        let walk: Box<dyn Iterator<Item = &(f32, f32)>> = if pass == 0 {
            Box::new(points.iter())
        } else {
            Box::new(points.iter().rev())
        };
        for p in walk {
            while out.len() >= start + 2 && turn(out[out.len() - 2], out[out.len() - 1], *p) <= 0.0
            {
                out.pop();
            }
            out.push(*p);
        }
        out.pop();
    }
    out
}

/// The smallest rectangle, at any angle, around an outline of pixel
/// centres, as upright as it can be: turned by no more than an eighth of
/// a turn. A pixel's own size is added.
fn smallest_rectangle(outline: &[(f32, f32)]) -> Line {
    let mut best: Option<(f32, Line)> = None;
    let n = outline.len();
    for i in 0..n.max(1) {
        let (a, b) = (outline[i], outline[(i + 1) % n]);
        let length = ((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt();
        let (ux, uy) = if length > 0.0 {
            ((b.0 - a.0) / length, (b.1 - a.1) / length)
        } else {
            (1.0, 0.0)
        };
        let (mut lo, mut hi) = ((f32::MAX, f32::MAX), (f32::MIN, f32::MIN));
        for p in outline {
            let (along, across) = (p.0 * ux + p.1 * uy, -p.0 * uy + p.1 * ux);
            lo = (lo.0.min(along), lo.1.min(across));
            hi = (hi.0.max(along), hi.1.max(across));
        }
        let (mut size, mut angle) = ((hi.0 - lo.0 + 1.0, hi.1 - lo.1 + 1.0), uy.atan2(ux));
        let mid = ((lo.0 + hi.0) / 2.0, (lo.1 + hi.1) / 2.0);
        let center = (mid.0 * ux - mid.1 * uy, mid.0 * uy + mid.1 * ux);
        while angle > std::f32::consts::FRAC_PI_4 {
            size = (size.1, size.0);
            angle -= std::f32::consts::FRAC_PI_2;
        }
        while angle < -std::f32::consts::FRAC_PI_4 {
            size = (size.1, size.0);
            angle += std::f32::consts::FRAC_PI_2;
        }
        let area = size.0 * size.1;
        if best.as_ref().is_none_or(|b| area < b.0) {
            best = Some((
                area,
                Line {
                    center,
                    size,
                    angle,
                },
            ));
        }
    }
    best.map_or(
        Line {
            center: (0.0, 0.0),
            size: (0.0, 0.0),
            angle: 0.0,
        },
        |b| b.1,
    )
}

/// The line cut out of the picture and turned upright, `height` pixels
/// high and as wide as its shape asks, within `8..=max_width`.
pub fn cut(picture: &RgbImage, line: &Line, height: u32, max_width: u32) -> RgbImage {
    let shape = line.size.0 / line.size.1.max(1.0);
    let width = ((shape * height as f32).round() as u32).clamp(8, max_width.max(8));
    let (sin, cos) = line.angle.sin_cos();
    // Several samples per pixel when the line is made much smaller.
    let fine = ((line.size.1 / height as f32).round() as u32).clamp(1, 4);
    let mut out = RgbImage::new(width, height);
    for (x, y, pixel) in out.enumerate_pixels_mut() {
        let mut sum = [0.0f32; 3];
        for sy in 0..fine {
            for sx in 0..fine {
                let fx = (x as f32 + (sx as f32 + 0.5) / fine as f32) / width as f32 - 0.5;
                let fy = (y as f32 + (sy as f32 + 0.5) / fine as f32) / height as f32 - 0.5;
                let (lx, ly) = (fx * line.size.0, fy * line.size.1);
                let at = (
                    line.center.0 + lx * cos - ly * sin,
                    line.center.1 + lx * sin + ly * cos,
                );
                let colour = sample(picture, at.0 - 0.5, at.1 - 0.5);
                for c in 0..3 {
                    sum[c] += colour[c];
                }
            }
        }
        let samples = (fine * fine) as f32;
        pixel.0 = sum.map(|v| (v / samples).round().clamp(0.0, 255.0) as u8);
    }
    out
}

/// The colour at a place between pixels; outside, the edge's colour.
fn sample(picture: &RgbImage, x: f32, y: f32) -> [f32; 3] {
    let (w, h) = (picture.width() as i64, picture.height() as i64);
    let (x0, y0) = (x.floor(), y.floor());
    let (fx, fy) = (x - x0, y - y0);
    let at = |dx: i64, dy: i64| {
        let px = (x0 as i64 + dx).clamp(0, w - 1) as u32;
        let py = (y0 as i64 + dy).clamp(0, h - 1) as u32;
        picture.get_pixel(px, py).0.map(f32::from)
    };
    let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
    std::array::from_fn(|i| {
        (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy
    })
}

#[cfg(test)]
#[path = "lines_tests.rs"]
mod tests;
