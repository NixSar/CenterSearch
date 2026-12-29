//! The Documents worker plugin: the CenterSearch service hands it documents
//! and gets their text back.

use std::io::Read;

use documents::{Asks, MAX_FILE, pdf, read};
use plugin_sdk::{Done, MAX_WORK_TEXT, Plugin, Work};

#[derive(Default)]
struct Documents {
    /// The PDF library, loaded when the first PDF comes.
    pdfium: Option<pdf::Library>,
}

impl Plugin for Documents {
    fn work(&mut self, work: &mut Work) -> Result<Done, String> {
        let mut bytes = Vec::new();
        work.file()
            .take(MAX_FILE + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "The file could not be read.")?;
        if bytes.len() as u64 > MAX_FILE {
            return Err("The file is larger than 256 MB.".into());
        }
        let asks = Asks {
            stop: &|| work.is_cancelled(),
            step: &|| work.step(),
        };
        let text = read(
            &bytes,
            work.extension(),
            MAX_WORK_TEXT,
            &mut self.pdfium,
            &asks,
        )?;
        let (text, cut) = text.done();
        Ok(Done::Text {
            model: "documents".into(),
            text,
            cut,
            boxes: Vec::new(),
        })
    }
}

fn main() {
    plugin_sdk::run("Documents", Documents::default())
}
