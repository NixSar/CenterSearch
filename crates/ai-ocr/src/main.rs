//! The ai-ocr worker plugin: the CenterSearch service hands it images and
//! gets their text back.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use ai_ocr::decode::{Kind, decode, kind};
use ai_ocr::engine::{Engine, Found, Watch, page};
use ai_ocr::pack::Pack;
use ai_ocr::pdf;
use ai_ocr::place::{self, Place, Placed};
use ai_ocr::script::{Script, Scripts, Use};
use ai_ocr::sys::ncnn;
use image::RgbImage;
use plugin_sdk::{
    Done, Hardware, MAX_WORK_TEXT, Plugin, Setting, SettingValue, TextBox, Work, WorkKind,
};

/// The most text one image gives, the most boxes, and the most text in
/// one box, as the service takes them.
const MAX_TEXT: usize = 1024 * 1024;
const MAX_BOXES: usize = 4 * 1024;
const MAX_BOX_TEXT: usize = 256;
/// The largest image file that is read.
const MAX_FILE: u64 = 256 * 1024 * 1024;

struct Ocr {
    scripts: Scripts,
    /// "Prefer NPU"; only the plugin file with the NPU's libraries has the
    /// setting.
    npu: bool,
    /// "Prefer GPU".
    gpu: bool,
    /// The model file the plugin brings, kept to load it again.
    model: Option<PathBuf>,
    engine: Placed<Engine>,
    /// The PDF library, loaded when the first PDF comes.
    pdfium: Option<pdf::Library>,
}

/// Loads the models of the file at `path` for one place.
fn load(path: Option<&Path>, place: Place) -> Result<Engine, String> {
    let path = path.ok_or("No model file is loaded.")?;
    match place {
        Place::Npu => npu::engine(),
        Place::Gpu => {
            ncnn::look_anew();
            Engine::load(&pack(path)?, true)
        }
        Place::Cpu => Engine::load(&pack(path)?, false),
    }
}

impl Ocr {
    fn load(&mut self) -> Result<(), String> {
        let Some(path) = &self.model else {
            return Ok(());
        };
        self.engine.load(&|place| load(Some(path), place))
    }

    /// The lines of a picture. An error is a fault that stays, also on the
    /// CPU.
    fn read(&mut self, picture: &RgbImage, watch: &dyn Watch) -> Result<Vec<Found>, String> {
        let path = self.model.as_deref();
        let load = |place| {
            let engine = load(path, place);
            watch.loaded();
            engine
        };
        let scripts = &self.scripts;
        self.engine
            .run(&load, |engine| engine.read(picture, scripts, watch))
    }
}

/// The answer after a fault that stays: the file waits and the service
/// starts the program again. The reason goes after "because".
fn give_back() -> Done {
    Done::GiveBack("reading failed on the CPU".into())
}

/// The work on a file, as the reading of a picture sees it.
struct Watched<'a>(&'a Work);

impl Watch for Watched<'_> {
    fn stop(&self) -> bool {
        self.0.is_cancelled()
    }

    fn loaded(&self) {
        self.0.step();
    }
}

fn pack(path: &Path) -> Result<Pack, String> {
    let bytes = std::fs::read(path).map_err(|_| "The model file could not be read.")?;
    Pack::read(&bytes)
}

/// Reading on the NPU, on Windows on ARM.
#[cfg(all(windows, target_arch = "aarch64"))]
mod npu {
    use std::sync::Arc;

    use ai_ocr::engine::Engine;
    use ai_ocr::fixed::{Load, Model};
    use ai_ocr::sys::onnx;

    /// The models, beside the program.
    const MODELS: &str = "pp-ocrv5-mobile-npu.csocr";

    /// The NPU's name, where there is one that can be used.
    pub fn name() -> Option<String> {
        onnx::npu().ok().map(|_| "Qualcomm Hexagon".to_owned())
    }

    /// The models beside the program, each loaded when it is first needed.
    pub fn engine() -> Result<Engine, String> {
        let npu = onnx::npu()?;
        let program = std::env::current_exe().map_err(|_| "The model file could not be read.")?;
        let pack = super::pack(&program.with_file_name(MODELS))?;
        let load: Load = Arc::new(move |bytes, width, height| {
            let model: Box<dyn Model> = Box::new(npu.load(bytes, width, height)?);
            Ok(model)
        });
        Engine::on_npu(&pack, &load)
    }
}

/// Other computers have no NPU the plugin can use.
#[cfg(not(all(windows, target_arch = "aarch64")))]
mod npu {
    use ai_ocr::engine::Engine;

    pub fn name() -> Option<String> {
        None
    }

    pub fn engine() -> Result<Engine, String> {
        Err("There is no NPU.".into())
    }
}

impl Plugin for Ocr {
    fn apply_settings(&mut self, values: &[Setting]) -> Result<(), String> {
        let (mut gpu, mut npu) = (self.gpu, self.npu);
        for Setting { key, value } in values {
            match (key.as_str(), value) {
                ("gpu", SettingValue::Bool(on)) => gpu = *on,
                ("npu", SettingValue::Bool(on)) => npu = *on,
                ("auto", SettingValue::Bool(on)) => self.scripts.auto = *on,
                (key, SettingValue::Text(choice)) => {
                    let script = Script::ALL.iter().position(|s| s.id() == key);
                    if let (Some(at), Some(to)) = (script, Use::parse(choice)) {
                        self.scripts.uses[at] = to;
                    }
                }
                _ => {}
            }
        }
        (self.gpu, self.npu) = (gpu, npu);
        if self.engine.reorder(place::order(npu, gpu)) {
            self.load()?;
        }
        Ok(())
    }

    fn hardware(&mut self) -> Option<Hardware> {
        Some(match self.engine.place()? {
            Place::Npu => Hardware {
                name: npu::name()?,
                memory_mb: 0,
                device: "NPU".into(),
            },
            Place::Gpu => {
                let (name, memory_mb) = ncnn::gpu()?;
                Hardware {
                    name,
                    memory_mb,
                    device: "GPU".into(),
                }
            }
            Place::Cpu => Hardware {
                name: "CPU".into(),
                memory_mb: 0,
                device: "CPU".into(),
            },
        })
    }

    fn load_model(&mut self, task: WorkKind, path: &Path) -> Result<(), String> {
        if task != WorkKind::Ocr {
            return Err("This plugin only reads text.".into());
        }
        self.model = Some(path.to_owned());
        self.load()
    }

    fn work(&mut self, work: &mut Work) -> Result<Done, String> {
        let mut bytes = Vec::new();
        work.file()
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "The image could not be read.")?;
        if bytes.len() as u64 > MAX_FILE {
            return Err("The image file is too large.".into());
        }
        let path = self.model.as_deref();
        self.engine
            .look_again(Instant::now(), &|place| load(path, place));
        let model = self.engine.engine()?.name.clone();
        let watch = Watched(work);
        if kind(&bytes) == Kind::Pdf {
            let library = match self.pdfium.take() {
                Some(library) => library,
                None => pdf::Library::beside_the_program()?,
            };
            let mut failed = false;
            let text = pdf::read(
                &library,
                &bytes,
                MAX_WORK_TEXT,
                &|| watch.stop(),
                &|| work.step(),
                &mut |picture| {
                    let found = self.read(picture, &watch);
                    failed = found.is_err();
                    Ok(page(&found?, MAX_TEXT))
                },
            );
            self.pdfium = Some(library);
            if failed {
                return Ok(give_back());
            }
            let (text, cut) = text?;
            return Ok(Done::Text {
                model,
                text,
                cut,
                boxes: Vec::new(),
            });
        }
        let picture = decode(&bytes, work.extension())?;
        drop(bytes);
        let Ok(found) = self.read(&picture, &watch) else {
            return Ok(give_back());
        };
        Ok(Done::Text {
            model,
            text: page(&found, MAX_TEXT),
            cut: false,
            boxes: boxes(&found, picture.width() as f32, picture.height() as f32),
        })
    }
}

/// The lines as the service takes them: places as shares of the picture.
fn boxes(found: &[Found], width: f32, height: f32) -> Vec<TextBox> {
    found
        .iter()
        .take(MAX_BOXES)
        .map(|f| {
            let (left, top, right, bottom) = f.line.bounds();
            let (x, y) = (
                (left / width).clamp(0.0, 1.0),
                (top / height).clamp(0.0, 1.0),
            );
            let mut end = f.text.len().min(MAX_BOX_TEXT);
            while !f.text.is_char_boundary(end) {
                end -= 1;
            }
            TextBox {
                x,
                y,
                width: ((right / width).clamp(0.0, 1.0) - x).max(0.0),
                height: ((bottom / height).clamp(0.0, 1.0) - y).max(0.0),
                text: f.text[..end].to_owned(),
                confidence: f.sure.clamp(0.0, 1.0),
            }
        })
        .collect()
}

fn main() {
    plugin_sdk::run(
        "OCR",
        Ocr {
            scripts: Scripts::default(),
            npu: false,
            gpu: true,
            model: None,
            engine: Placed::new(place::order(false, true)),
            pdfium: None,
        },
    )
}
