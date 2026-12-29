//! OCR of one text line: the line's picture as the reading model wants
//! it, and the model's answer as text.

use image::RgbImage;

use crate::sys::ncnn::Tensor;

/// The height a reading model takes a line at, in pixels.
pub const LINE_HEIGHT: u32 = 48;

/// A line's picture ([`LINE_HEIGHT`] high) as the model's input: blue,
/// green, red planes, each value from -1 to 1.
pub fn input(line: &RgbImage) -> Tensor {
    let (width, height) = (line.width() as usize, line.height() as usize);
    let plane = width * height;
    let mut data = vec![0.0f32; plane * 3];
    for (i, pixel) in line.pixels().enumerate() {
        let [r, g, b] = pixel.0;
        for (channel, value) in [b, g, r].into_iter().enumerate() {
            data[channel * plane + i] = f32::from(value) / 127.5 - 1.0;
        }
    }
    Tensor {
        width,
        height,
        channels: 3,
        data,
    }
}

/// The empty stretch between two lines of a strip, in pixels.
pub const GAP: usize = 48;

/// Several lines side by side as one input of a reading model: a run of
/// the model costs about the same for one line as for many.
pub struct Strip {
    pub input: Tensor,
    /// Where each line lies in the strip: its first pixel column and the
    /// one after its last.
    pub spans: Vec<(usize, usize)>,
}

/// Puts lines ([`LINE_HEIGHT`] high) side by side, [`GAP`] apart. The
/// values are blue, green, red planes from -1 to 1; between the lines
/// they are 0, which the models know as "nothing here".
pub fn strip(lines: &[&RgbImage]) -> Strip {
    let height = LINE_HEIGHT as usize;
    let mut spans = Vec::with_capacity(lines.len());
    let mut width = 0;
    for line in lines {
        if width > 0 {
            width += GAP;
        }
        spans.push((width, width + line.width() as usize));
        width += line.width() as usize;
    }
    let plane = width * height;
    let mut data = vec![0.0f32; plane * 3];
    for (line, (start, _)) in lines.iter().zip(&spans) {
        for (x, y, pixel) in line.enumerate_pixels() {
            if y as usize >= height {
                continue;
            }
            let at = y as usize * width + start + x as usize;
            let [r, g, b] = pixel.0;
            for (channel, value) in [b, g, r].into_iter().enumerate() {
                data[channel * plane + at] = f32::from(value) / 127.5 - 1.0;
            }
        }
    }
    Strip {
        input: Tensor {
            width,
            height,
            channels: 3,
            data,
        },
        spans,
    }
}

/// A character list from a pack: one entry per row. An empty row is an
/// entry too: the model counts it.
pub fn characters(text: &str) -> Vec<String> {
    text.split('\n').map(str::to_owned).collect()
}

/// The text of each line of a strip in a reading model's answer, and how
/// sure the model is of it (0 to 1, the mean over the characters). The
/// answer has one row per step, left to right over the strip's `width`,
/// and one number per class: class 0 is "nothing", then the characters in
/// the list's order, then the space. The same character in steps that
/// follow each other counts once. A step between two lines belongs to the
/// nearer one.
pub fn texts(
    answer: &Tensor,
    characters: &[String],
    width: usize,
    spans: &[(usize, usize)],
) -> Result<Vec<(String, f32)>, String> {
    let (classes, steps) = (answer.width, answer.height);
    if classes != characters.len() + 2 || steps == 0 || answer.data.len() != classes * steps {
        return Err("The reading model and its character list do not fit together.".into());
    }
    let mut lines = vec![(String::new(), 0.0f32, 0u32); spans.len()];
    let (mut line, mut before) = (0, 0usize);
    for (at, step) in answer.data.chunks(classes).enumerate() {
        let x = (at as f32 + 0.5) * width as f32 / steps as f32;
        while line + 1 < spans.len() && x >= (spans[line].1 + GAP / 2) as f32 {
            line += 1;
            before = 0;
        }
        let (best, chance) =
            step.iter().enumerate().fold(
                (0, f32::MIN),
                |a, (i, v)| if *v > a.1 { (i, *v) } else { a },
            );
        if best != 0 && best != before {
            let Some((text, sure, kept)) = lines.get_mut(line) else {
                break;
            };
            match characters.get(best - 1) {
                Some(character) => text.push_str(character),
                None => text.push(' '),
            }
            *sure += chance;
            *kept += 1;
        }
        before = best;
    }
    Ok(lines
        .into_iter()
        .map(|(text, sure, kept)| {
            let text = text.trim().to_owned();
            if text.is_empty() {
                (text, 0.0)
            } else {
                (text, sure / kept as f32)
            }
        })
        .collect())
}

/// The text of an answer for one line alone.
pub fn text(answer: &Tensor, characters: &[String]) -> Result<(String, f32), String> {
    let mut lines = texts(answer, characters, answer.height, &[(0, answer.height)])?;
    Ok(lines.pop().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An answer whose step `i` is sure, by `chance`, of class `steps[i]`.
    fn answer(steps: &[(usize, f32)], classes: usize) -> Tensor {
        let mut data = vec![0.0; steps.len() * classes];
        for (i, (class, chance)) in steps.iter().enumerate() {
            data[i * classes + class] = *chance;
        }
        Tensor {
            width: classes,
            height: steps.len(),
            channels: 1,
            data,
        }
    }

    #[test]
    fn steps_become_text_with_repeats_and_nothing_left_out() {
        let list = characters("a\nb\nč");
        assert_eq!(list, ["a", "b", "č"]);
        assert_eq!(characters("a\n\nb"), ["a", "", "b"]);
        // a a _ a b <space> č _ : "aab č".
        let steps = [
            (1, 0.9),
            (1, 0.8),
            (0, 1.0),
            (1, 0.7),
            (2, 0.9),
            (4, 0.5),
            (3, 1.0),
            (0, 1.0),
        ];
        let (text_read, sure) = text(&answer(&steps, 5), &list).unwrap();
        assert_eq!(text_read, "aab č");
        let mean = (0.9 + 0.7 + 0.9 + 0.5 + 1.0) / 5.0;
        assert!((sure - mean).abs() < 1e-6, "{sure}");
    }

    #[test]
    fn nothing_read_is_empty_and_not_sure() {
        let list = characters("a");
        assert_eq!(
            text(&answer(&[(0, 1.0), (2, 0.9)], 3), &list).unwrap(),
            (String::new(), 0.0)
        );
    }

    #[test]
    fn a_list_that_does_not_fit_the_model_is_refused() {
        assert!(text(&answer(&[(1, 1.0)], 5), &characters("a")).is_err());
    }

    #[test]
    fn a_line_goes_in_as_blue_green_red_from_minus_one_to_one() {
        let mut line = RgbImage::new(2, 1);
        line.put_pixel(0, 0, image::Rgb([255, 0, 0]));
        let tensor = input(&line);
        assert_eq!((tensor.width, tensor.height, tensor.channels), (2, 1, 3));
        assert_eq!(tensor.data, [-1.0, -1.0, -1.0, -1.0, 1.0, -1.0]);
    }
    #[test]
    fn lines_are_joined_a_gap_apart_and_read_back_line_by_line() {
        let (a, b) = (
            RgbImage::from_pixel(16, 48, image::Rgb([255; 3])),
            RgbImage::new(32, 48),
        );
        let joined = strip(&[&a, &b]);
        assert_eq!(joined.spans, [(0, 16), (16 + GAP, 48 + GAP)]);
        assert_eq!((joined.input.width, joined.input.height), (48 + GAP, 48));
        // White, then nothing, then black.
        assert_eq!(
            (
                joined.input.data[0],
                joined.input.data[20],
                joined.input.data[16 + GAP]
            ),
            (1.0, 0.0, -1.0)
        );

        // One step for every 8 pixels: 2 for the first line, 6 for the
        // gap, 4 for the second.
        let list = characters("a\nb");
        let steps = [
            (1, 0.9),
            (1, 0.9),
            (0, 1.0),
            (0, 1.0),
            (2, 0.5),
            (0, 1.0),
            (0, 1.0),
            (0, 1.0),
            (1, 0.8),
            (1, 0.8),
            (2, 0.6),
            (0, 1.0),
        ];
        let read = texts(&answer(&steps, 4), &list, joined.input.width, &joined.spans).unwrap();
        // The stray "b" in the gap is nearer the first line; the "a" that
        // starts the second is not taken for a repeat of the first's.
        assert_eq!(read[0].0, "ab");
        assert_eq!(read[1].0, "ab");
        assert!((read[1].1 - 0.7).abs() < 1e-6);
    }
}
