//! The whole work on one image: find the lines, read each with the script
//! that fits, put the lines in reading order.

use std::sync::atomic::{AtomicUsize, Ordering};

use image::RgbImage;

use crate::fixed::{self, Answer, Fixed, Load, Model};
use crate::lines::{self, Line};
use crate::pack::Pack;
use crate::read::{self, GAP, LINE_HEIGHT, Strip};
use crate::script::{self, Script, Scripts};
use crate::sys::ncnn::{self, Net, Tensor};

/// The widest a line is given to a reading model, in pixels.
const MAX_LINE_WIDTH: u32 = 1536;

/// One line that was read.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub line: Line,
    pub script: Script,
    pub text: String,
    /// How sure the reading model is, 0 to 1.
    pub sure: f32,
}

/// Goes along with the work on one picture.
pub trait Watch: Sync {
    /// Whether the work is to end.
    fn stop(&self) -> bool;

    /// A model the work needs is loaded.
    fn loaded(&self) {}
}

impl<F: Fn() -> bool + Sync> Watch for F {
    fn stop(&self) -> bool {
        self()
    }
}

/// The loaded models of a pack.
pub struct Engine {
    /// The pack's own name for its models.
    pub name: String,
    /// The lines read alone at once; `None`: as many as the CPU has
    /// cores.
    at_once: Option<usize>,
    /// The widest strip of lines the reading models take, in pixels.
    widest: usize,
    pub(crate) finder: Box<dyn Model>,
    pub(crate) readers: Vec<Reader>,
}

impl Engine {
    /// Loads the text-line model and every reading model the pack holds, on
    /// the GPU or on the CPU. For the CPU no GPU is looked for.
    pub fn load(pack: &Pack, gpu: bool) -> Result<Self, String> {
        if gpu && ncnn::gpu().is_none() {
            return Err("There is no GPU.".into());
        }
        let finder = Net::load(pack.text("det.param")?, pack.bytes("det.bin")?, gpu)?;
        let mut readers: Vec<Reader> = Vec::new();
        for script in Script::ALL {
            let id = script.id();
            if pack.get(&format!("{id}.param")).is_none() {
                continue;
            }
            let net = Net::load(
                pack.text(&format!("{id}.param"))?,
                pack.bytes(&format!("{id}.bin"))?,
                gpu,
            )?;
            let characters = read::characters(pack.text(&format!("{id}.dict"))?);
            readers.push((script, Box::new(net), characters));
        }
        Self::of(
            pack,
            gpu.then_some(ALONE_AT_ONCE),
            MAX_STRIP,
            Box::new(finder),
            readers,
        )
    }

    /// The models of a pack for the NPU (`det.onnx`, `<script>.onnx`,
    /// `<script>.dict`). The text-line model is loaded by `load` now, so
    /// that an NPU which takes no model is found out here; each reading
    /// model when it is first needed.
    pub fn on_npu(pack: &Pack, load: &Load) -> Result<Self, String> {
        let model = |file: &str, size: (usize, usize), answer| -> Result<_, String> {
            let bytes = pack.bytes(file)?;
            Ok(Box::new(Fixed::new(bytes, size, answer, load.clone())))
        };
        let finder = model("det.onnx", fixed::FINDER_SIZE, Answer::Map)?;
        finder.prepare()?;
        let mut readers: Vec<Reader> = Vec::new();
        for script in Script::ALL {
            let id = script.id();
            let file = format!("{id}.onnx");
            if pack.get(&file).is_none() {
                continue;
            }
            let net = model(&file, fixed::READER_SIZE, Answer::Steps)?;
            let characters = read::characters(pack.text(&format!("{id}.dict"))?);
            readers.push((script, net, characters));
        }
        Self::of(pack, Some(ALONE_ON_NPU), fixed::WIDEST, finder, readers)
    }

    fn of(
        pack: &Pack,
        at_once: Option<usize>,
        widest: usize,
        finder: Box<dyn Model>,
        readers: Vec<Reader>,
    ) -> Result<Self, String> {
        if readers.is_empty() {
            return Err("The model file has no reading model.".into());
        }
        Ok(Self {
            name: name(pack.text("name").unwrap_or("")),
            at_once,
            widest,
            finder,
            readers,
        })
    }

    /// The widest strip a reading model of this pack gets.
    fn strip_width(&self, model: &Reader) -> usize {
        strip_width(model.2.len() + 2).min(self.widest)
    }

    /// The scripts this pack reads.
    pub fn scripts(&self) -> Vec<Script> {
        self.readers.iter().map(|r| r.0).collect()
    }

    /// The lines of a picture, read, in reading order.
    ///
    /// 1. The small models the settings allow, and a large one (Chinese,
    ///    Korean) on "Always use", each read all lines in joined runs. A
    ///    model's joined readings are kept only if it is sure of the lines
    ///    on average and has read each one: lines in a script it does not
    ///    know spoil its reading of the others. Lines of one or two
    ///    characters have no say in that.
    ///    If none of them is, the remaining large models try the same.
    /// 2. A line is done when a kept reading is sure of it, and either
    ///    its text is in a script of its own or the Latin model's reading
    ///    is among the kept ones (only it knows letters such as č and ñ).
    /// 3. Every other line is read alone: by the Latin model if all it
    ///    lacks is that model's reading, else by each allowed model that
    ///    has no kept reading of it.
    /// 4. Of a line's readings the best is taken ([`script::best`]).
    ///
    /// `watch` is asked whether to stop between the rounds, and before each
    /// load, strip and line of them; when it says yes the work ends with
    /// nothing read. An error is a fault of the models or of what
    /// they run on, never of the picture.
    pub fn read(
        &self,
        picture: &RgbImage,
        scripts: &Scripts,
        watch: &dyn Watch,
    ) -> Result<Vec<Found>, String> {
        if watch.stop() {
            return Ok(Vec::new());
        }
        self.finder.prepare()?;
        watch.loaded();
        let mut parts = Vec::new();
        for (top, height) in lines::parts(picture.width(), picture.height()) {
            if watch.stop() {
                return Ok(Vec::new());
            }
            let part;
            let from = if height == picture.height() {
                picture
            } else {
                part =
                    image::imageops::crop_imm(picture, 0, top, picture.width(), height).to_image();
                &part
            };
            let input = lines::input(from);
            let map = self.finder.run(&input)?;
            if (map.width, map.height) != (input.width, input.height) {
                return Err("The text-line model's answer has the wrong size.".into());
            }
            parts.push((top, height, lines::find(&map, (from.width(), height))));
        }
        let mut found = lines::join(parts, picture.height());
        in_reading_order(&mut found);
        if found.is_empty() || watch.stop() {
            return Ok(Vec::new());
        }
        let pieces = cut_all(picture, &found);
        let allowed: Vec<&Reader> = scripts
            .allowed()
            .into_iter()
            .filter_map(|s| self.readers.iter().find(|r| r.0 == s))
            .collect();
        let joined: Vec<&Reader> = allowed
            .iter()
            .copied()
            .filter(|r| r.2.len() <= LARGE || scripts.always(r.0))
            .collect();
        let mut readings: Vec<Vec<Reading>> = vec![Vec::new(); found.len()];
        self.read_joined(&joined, &pieces, watch, &mut readings)?;
        if watch.stop() {
            return Ok(Vec::new());
        }
        // A picture none of them knows may be all Chinese or Korean.
        if readings.iter().all(Vec::is_empty) {
            let large: Vec<&Reader> = allowed
                .iter()
                .copied()
                .filter(|r| joined.iter().all(|j| j.0 != r.0))
                .collect();
            self.read_joined(&large, &pieces, watch, &mut readings)?;
            if watch.stop() {
                return Ok(Vec::new());
            }
        }
        let has = |line: &[Reading], script: Script| line.iter().any(|r| r.0 == script);
        let latin = allowed.iter().copied().find(|r| r.0 == Script::Latin);
        let mut alone: Vec<(usize, &Reader)> = Vec::new();
        for (i, line) in readings.iter().enumerate() {
            let sure =
                taken(line, &allowed).filter(|r| r.2 >= script::DOUBT && r.1.chars().count() >= 4);
            match (sure, latin) {
                (Some(reading), _) if own_script(&reading.1) => {}
                (Some(_), None) => {}
                (Some(_), Some(latin)) => {
                    if !has(line, Script::Latin) {
                        alone.push((i, latin));
                    }
                }
                (None, _) => {
                    alone.extend(allowed.iter().filter(|r| !has(line, r.0)).map(|r| (i, *r)));
                }
            }
        }
        self.read_alone(&alone, &pieces, watch, &mut readings)?;
        if watch.stop() {
            return Ok(Vec::new());
        }
        Ok(found
            .iter()
            .zip(&readings)
            .filter_map(|(line, readings)| {
                let (script, text, sure) = taken(readings, &allowed)?;
                Some(Found {
                    line: *line,
                    script: *script,
                    text: text.clone(),
                    sure: *sure,
                })
            })
            .collect())
    }

    /// Each of `models` reads all lines in joined runs; the readings of a
    /// model that knows the lines are added to `readings`. The models
    /// run at the same time, each on one thread. When `watch` says stop the
    /// work ends with some or all of it not read.
    fn read_joined(
        &self,
        models: &[&Reader],
        pieces: &[RgbImage],
        watch: &dyn Watch,
        readings: &mut [Vec<Reading>],
    ) -> Result<(), String> {
        let Some((first, rest)) = models.split_first() else {
            return Ok(());
        };
        if !prepared(models, watch)? {
            return Ok(());
        }
        // The strips, made once for the models that take the same width.
        let mut strips: Vec<(usize, Vec<Strip>)> = Vec::new();
        for model in models {
            let width = self.strip_width(model);
            if strips.iter().all(|s| s.0 != width) {
                strips.push((width, in_strips(pieces, width)));
            }
        }
        let one = |model: &Reader| -> Result<Vec<(String, f32)>, String> {
            let width = self.strip_width(model);
            let strips = &strips.iter().find(|s| s.0 == width).expect("made above").1;
            let mut read = Vec::with_capacity(pieces.len());
            for strip in strips {
                if watch.stop() {
                    return Ok(Vec::new());
                }
                let answer = model.1.run(&strip.input)?;
                read.extend(read::texts(
                    &answer,
                    &model.2,
                    strip.input.width,
                    &strip.spans,
                )?);
            }
            Ok(read)
        };
        let results: Vec<Result<Vec<(String, f32)>, String>> = std::thread::scope(|scope| {
            let others: Vec<_> = rest.iter().map(|m| scope.spawn(|| one(m))).collect();
            let mut results = vec![one(first)];
            for other in others {
                results.push(
                    other
                        .join()
                        .unwrap_or_else(|_| Err("A model could not be run.".into())),
                );
            }
            results
        });
        let short: Vec<bool> = pieces.iter().map(|p| p.width() <= SHORT).collect();
        for (model, result) in models.iter().zip(results) {
            let read = result?;
            if read.len() != pieces.len() || !known(&read, &short) {
                continue;
            }
            for (line, (text, sure)) in readings.iter_mut().zip(read) {
                // A short line it did not read well is read alone.
                if sure >= READ && !text.is_empty() {
                    line.push((model.0, text, sure));
                }
            }
        }
        Ok(())
    }

    /// Reads each line of `work` alone with its model and adds what is
    /// read to `readings`, until `watch` says stop. Several run at once.
    fn read_alone(
        &self,
        work: &[(usize, &Reader)],
        pieces: &[RgbImage],
        watch: &dyn Watch,
        readings: &mut [Vec<Reading>],
    ) -> Result<(), String> {
        let mut models: Vec<&Reader> = Vec::new();
        for (_, model) in work {
            if models.iter().all(|m| m.0 != model.0) {
                models.push(model);
            }
        }
        if !prepared(&models, watch)? {
            return Ok(());
        }
        let next = AtomicUsize::new(0);
        let one = || -> Vec<(usize, Result<Reading, String>)> {
            let mut read = Vec::new();
            // The line a thread read last, as the models take it.
            let mut ready: Option<(usize, Tensor)> = None;
            while let Some((line, model)) = work.get(next.fetch_add(1, Ordering::Relaxed)) {
                if watch.stop() {
                    break;
                }
                if ready.as_ref().is_none_or(|r| r.0 != *line) {
                    ready = Some((*line, read::input(&pieces[*line])));
                }
                let input = &ready.as_ref().expect("set above").1;
                let reading = model
                    .1
                    .run(input)
                    .and_then(|answer| read::text(&answer, &model.2))
                    .map(|(text, sure)| (model.0, text, sure));
                read.push((*line, reading));
            }
            read
        };
        let threads = self
            .at_once
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, usize::from))
            .min(work.len());
        let results: Vec<(usize, Result<Reading, String>)> = std::thread::scope(|scope| {
            let others: Vec<_> = (1..threads).map(|_| scope.spawn(one)).collect();
            let mut results = one();
            for other in others {
                results.extend(
                    other
                        .join()
                        .unwrap_or_else(|_| vec![(0, Err("A model could not be run.".into()))]),
                );
            }
            results
        });
        for (line, result) in results {
            readings[line].push(result?);
        }
        Ok(())
    }
}

/// One script's reading of a line: the text and how sure the model is.
type Reading = (Script, String, f32);
type Reader = (Script, Box<dyn Model>, Vec<String>);

/// Loads the models that are not loaded yet, one after the other; `false`
/// when `watch` said stop before one of them.
fn prepared(models: &[&Reader], watch: &dyn Watch) -> Result<bool, String> {
    for model in models {
        if watch.stop() {
            return Ok(false);
        }
        model.1.prepare()?;
        watch.loaded();
    }
    Ok(true)
}

/// A model with more characters than this is a large one: a run of it
/// costs by the width of what it reads.
const LARGE: usize = 4096;
/// The widest strip any model gets, in pixels, and the most numbers one
/// answer may hold.
const MAX_STRIP: usize = 8192;
const MAX_ANSWER: usize = 16 * 1024 * 1024;
/// A model knows the lines of a picture when it is this sure of them on
/// average and at least half sure of each.
const KNOWN: f32 = 0.9;
/// This sure of a line, a model has read it.
const READ: f32 = 0.5;
/// A line cut out no wider than this, in pixels, holds one or two
/// characters: too little to tell by whether a model knows the script.
const SHORT: u32 = 2 * LINE_HEIGHT;

/// Whether a model knows the lines it read; `short` says which of them
/// are too short to tell. Where all are, they are what there is to go by.
fn known(read: &[(String, f32)], short: &[bool]) -> bool {
    let all_short = short.iter().all(|s| *s);
    let told = || {
        read.iter()
            .zip(short)
            .filter(|(_, short)| all_short || !**short)
            .map(|(read, _)| read)
    };
    let sum: f32 = told().map(|r| r.1).sum();
    sum >= KNOWN * told().count() as f32 && told().all(|r| r.1 >= READ && !r.0.is_empty())
}
/// The lines read alone at once on the GPU.
const ALONE_AT_ONCE: usize = 8;
/// The same on the NPU, which runs one model at a time: the next line is
/// ready when it is done with one.
const ALONE_ON_NPU: usize = 2;

/// The widest strip a model with this many classes gets: its answer has a
/// row of `classes` numbers for every 8 pixels.
fn strip_width(classes: usize) -> usize {
    (MAX_ANSWER / classes.max(1) * 8).clamp(MAX_LINE_WIDTH as usize, MAX_STRIP)
}

/// All lines, in their order, as strips no wider than `width`.
fn in_strips(pieces: &[RgbImage], width: usize) -> Vec<Strip> {
    let mut strips = Vec::new();
    let mut start = 0;
    while start < pieces.len() {
        let (mut end, mut wide) = (start + 1, pieces[start].width() as usize);
        while end < pieces.len() && wide + GAP + pieces[end].width() as usize <= width {
            wide += GAP + pieces[end].width() as usize;
            end += 1;
        }
        strips.push(read::strip(&pieces[start..end].iter().collect::<Vec<_>>()));
        start = end;
    }
    strips
}

/// Every line cut out of the picture, on several threads.
fn cut_all(picture: &RgbImage, lines: &[Line]) -> Vec<RgbImage> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(8);
    let each = lines.len().div_ceil(threads).max(1);
    let cut = |lines: &[Line]| -> Vec<RgbImage> {
        lines
            .iter()
            .map(|line| lines::cut(picture, line, LINE_HEIGHT, MAX_LINE_WIDTH))
            .collect()
    };
    std::thread::scope(|scope| {
        let parts: Vec<_> = lines
            .chunks(each)
            .map(|part| scope.spawn(move || cut(part)))
            .collect();
        parts
            .into_iter()
            .zip(lines.chunks(each))
            .flat_map(|(part, lines)| part.join().unwrap_or_else(|_| cut(lines)))
            .collect()
    })
}

/// Whether a text is in a script of its own: most of its letters are not
/// the plain Latin ones every model reads.
fn own_script(text: &str) -> bool {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    let plain = text.chars().filter(char::is_ascii_alphabetic).count();
    plain * 2 < letters
}

/// The reading of a line that is taken; `allowed` gives the scripts'
/// order.
fn taken<'a>(readings: &'a [Reading], allowed: &[&Reader]) -> Option<&'a Reading> {
    let mut ordered: Vec<&Reading> = readings.iter().collect();
    ordered.sort_by_key(|r| allowed.iter().position(|a| a.0 == r.0));
    let texts: Vec<(&str, f32)> = ordered.iter().map(|r| (r.1.as_str(), r.2)).collect();
    script::best(&texts).map(|best| ordered[best])
}

/// The pack's name for its models, as the service takes it: not empty,
/// at most 64 characters.
fn name(from: &str) -> String {
    let name: String = from
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    if name.is_empty() {
        "OCR models".to_owned()
    } else {
        name
    }
}

/// Orders lines as they are read: rows top to bottom, and in a row left
/// to right. Lines whose middles are within half a line's height of each
/// other are one row.
pub fn in_reading_order(lines: &mut [Line]) {
    lines.sort_by(|a, b| a.center.1.total_cmp(&b.center.1));
    let mut start = 0;
    while start < lines.len() {
        let (top, height) = (lines[start].center.1, lines[start].size.1);
        let mut end = start + 1;
        while end < lines.len() && lines[end].center.1 - top < height / 2.0 {
            end += 1;
        }
        lines[start..end].sort_by(|a, b| a.center.0.total_cmp(&b.center.0));
        start = end;
    }
}

/// The text of a picture: one row per line, lines of one row parted by a
/// space. At most `limit` bytes, cut at a whole character.
pub fn page(found: &[Found], limit: usize) -> String {
    let mut text = String::new();
    for (i, f) in found.iter().enumerate() {
        if i > 0 {
            let before = &found[i - 1].line;
            let same_row = f.line.center.1 - before.center.1 < before.size.1 / 2.0
                && f.line.center.0 > before.center.0;
            text.push(if same_row { ' ' } else { '\n' });
        }
        text.push_str(&f.text);
    }
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    /// Finds lines, one under the other, and reads "ab" in each.
    struct Fake(usize);

    impl Model for Fake {
        fn run(&self, input: &Tensor) -> Result<Tensor, String> {
            assert_eq!(input.width, self.0);
            if input.height == 48 {
                let mut data = vec![0.0; input.width / 8 * 4];
                for (step, class) in [(1, 1), (3, 2)] {
                    data[step * 4 + class] = 0.99;
                }
                return Ok(Tensor {
                    width: 4,
                    height: input.width / 8,
                    channels: 1,
                    data,
                });
            }
            let mut map = vec![0.0; input.width * input.height];
            for (y, row) in map.chunks_mut(input.width).enumerate() {
                if (40..60).contains(&(y % 100)) {
                    row[30..230].fill(0.9);
                }
            }
            Ok(Tensor {
                width: input.width,
                height: input.height,
                channels: 1,
                data: map,
            })
        }
    }

    type Loads = Arc<Mutex<Vec<(Vec<u8>, usize, usize)>>>;

    /// An NPU engine of the models above, and what it loaded.
    fn on_npu(scripts: &[&str]) -> (Engine, Loads) {
        let loads = Loads::default();
        let seen = loads.clone();
        let load: Load = Arc::new(move |bytes, width, height| {
            seen.lock().unwrap().push((bytes.to_vec(), width, height));
            Ok(Box::new(Fake(width)))
        });
        let mut pack = Pack::default();
        pack.add("det.onnx", b"det".to_vec());
        for script in scripts {
            pack.add(&format!("{script}.onnx"), script.as_bytes().to_vec());
            pack.add(&format!("{script}.dict"), b"a\nb".to_vec());
        }
        (Engine::on_npu(&pack, &load).unwrap(), loads)
    }

    fn found(x: f32, y: f32, text: &str) -> Found {
        Found {
            line: Line {
                center: (x, y),
                size: (100.0, 20.0),
                angle: 0.0,
            },
            script: Script::Latin,
            text: text.to_owned(),
            sure: 1.0,
        }
    }

    #[test]
    fn lines_are_ordered_by_row_then_from_the_left() {
        let mut lines: Vec<Line> = [(300.0, 104.0), (50.0, 200.0), (60.0, 100.0), (200.0, 96.0)]
            .map(|(x, y)| found(x, y, "").line)
            .to_vec();
        in_reading_order(&mut lines);
        let places: Vec<(f32, f32)> = lines.iter().map(|l| l.center).collect();
        assert_eq!(
            places,
            [(60.0, 100.0), (200.0, 96.0), (300.0, 104.0), (50.0, 200.0)]
        );
    }

    #[test]
    fn the_page_has_a_row_per_row_of_lines() {
        let read = [
            found(60.0, 100.0, "Good"),
            found(200.0, 96.0, "day"),
            found(50.0, 200.0, "all"),
        ];
        assert_eq!(page(&read, 1000), "Good day\nall");
        assert_eq!(page(&[], 1000), "");
    }

    #[test]
    fn the_page_is_cut_at_a_whole_character() {
        let read = [found(0.0, 0.0, "aéè")];
        assert_eq!(page(&read, 2), "a");
        assert_eq!(page(&read, 3), "aé");
    }
    #[test]
    fn a_pack_without_a_usable_name_gets_one() {
        assert_eq!(name("  PP-OCRv5 mobile\n"), "PP-OCRv5 mobile");
        assert_eq!(name(" \n"), "OCR models");
        assert_eq!(name(&"x".repeat(300)).len(), 64);
    }

    #[test]
    fn a_text_in_plain_latin_letters_is_not_in_a_script_of_its_own() {
        assert!(!own_script("Invoice 2048"));
        assert!(!own_script("Příliš žluťoučký kůň"));
        assert!(own_script("Брза лисица"));
        assert!(own_script("苹果 iPhone 手机壳保护套"));
        assert!(!own_script("2048"));
    }

    #[test]
    fn a_model_knows_the_lines_when_sure_on_average_and_none_is_unread() {
        let read = |sure: &[f32]| -> Vec<(String, f32)> {
            sure.iter().map(|s| ("x".to_owned(), *s)).collect()
        };
        let long = [false; 3];
        assert!(known(&read(&[0.99, 0.95, 0.85]), &long));
        assert!(!known(&read(&[0.99, 0.99, 0.4]), &long));
        assert!(!known(&read(&[0.85, 0.85, 0.85]), &long));
        let unread = [("x".to_owned(), 0.99), (String::new(), 0.99)];
        assert!(!known(&unread, &long[..2]));
    }

    #[test]
    fn a_short_line_has_no_say_in_whether_a_model_knows_the_lines() {
        let read: Vec<(String, f32)> = [0.99, 0.95, 0.2].map(|s| ("x".to_owned(), s)).to_vec();
        assert!(known(&read, &[false, false, true]));
        assert!(!known(&read, &[true, true, false]));
        // Nothing but short lines: they are judged.
        assert!(!known(&read, &[true, true, true]));
        assert!(known(&read[..2], &[true, true]));
    }

    #[test]
    fn an_npu_pack_loads_its_readers_when_a_picture_comes_and_reads_in_its_sizes() {
        let load: Load = Arc::new(|_, width, _| Ok(Box::new(Fake(width))));
        let mut pack = Pack::default();
        assert!(Engine::on_npu(&pack, &load).is_err());
        pack.add("det.onnx", b"det".to_vec());
        assert!(Engine::on_npu(&pack, &load).is_err(), "no reading model");
        let (engine, loads) = on_npu(&["latin"]);
        assert_eq!(engine.scripts(), [Script::Latin]);
        assert_eq!(
            loads.lock().unwrap().len(),
            1,
            "an NPU that takes no model shows"
        );
        let refuses: Load = Arc::new(|_, _, _| Err("no".into()));
        pack.add("latin.onnx", b"latin".to_vec());
        pack.add("latin.dict", b"a".to_vec());
        assert_eq!(Engine::on_npu(&pack, &refuses).err().unwrap(), "no");
        let picture = RgbImage::from_pixel(320, 128, image::Rgb([255; 3]));
        let found = engine
            .read(&picture, &Scripts::default(), &|| false)
            .unwrap();
        assert_eq!(page(&found, 100), "ab");
        assert_eq!(
            *loads.lock().unwrap(),
            [(b"det".to_vec(), 960, 960), (b"latin".to_vec(), 1536, 48)]
        );
    }

    #[test]
    fn many_lines_are_read_on_the_npu_in_strips_that_fit() {
        let (engine, _) = on_npu(&["latin"]);
        // Nine lines: together far wider than one strip may be.
        let picture = RgbImage::from_pixel(320, 928, image::Rgb([255; 3]));
        let found = engine
            .read(&picture, &Scripts::default(), &|| false)
            .unwrap();
        assert_eq!(found.len(), 9);
    }

    #[test]
    fn no_more_models_are_loaded_once_the_work_is_ended() {
        let (engine, loads) = on_npu(&["latin", "cyrillic", "greek"]);
        let picture = RgbImage::from_pixel(320, 128, image::Rgb([255; 3]));
        let stop = || loads.lock().unwrap().len() >= 2;
        let found = engine.read(&picture, &Scripts::default(), &stop).unwrap();
        assert!(found.is_empty());
        assert_eq!(loads.lock().unwrap().len(), 2);
    }

    /// Counts the loads it is told of.
    struct Told(AtomicUsize);

    impl Watch for Told {
        fn stop(&self) -> bool {
            false
        }

        fn loaded(&self) {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }

    #[test]
    fn each_model_loaded_within_the_work_is_told() {
        let (engine, loads) = on_npu(&["latin", "cyrillic", "greek"]);
        let picture = RgbImage::from_pixel(320, 128, image::Rgb([255; 3]));
        let told = Told(AtomicUsize::new(0));
        engine.read(&picture, &Scripts::default(), &told).unwrap();
        let loads = loads.lock().unwrap().len();
        assert_eq!(loads, 4);
        assert!(told.0.load(Ordering::Relaxed) >= loads);
    }

    #[test]
    fn strips_hold_all_lines_in_order_within_the_width() {
        let pieces: Vec<RgbImage> = [100, 200, 300, 1000].map(|w| RgbImage::new(w, 48)).to_vec();
        let strips = in_strips(&pieces, 700);
        let spans: Vec<usize> = strips.iter().map(|s| s.spans.len()).collect();
        assert_eq!(spans, [3, 1]);
        assert_eq!(strips[0].input.width, 600 + 2 * GAP);
        // A model with many characters gets narrower strips, but never
        // narrower than one line.
        assert_eq!(strip_width(840), MAX_STRIP);
        assert!(strip_width(18_385) < MAX_STRIP);
        assert_eq!(strip_width(usize::MAX), MAX_LINE_WIDTH as usize);
    }
}
