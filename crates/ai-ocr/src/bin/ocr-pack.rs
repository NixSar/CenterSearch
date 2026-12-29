//! Makes the model pack for ai-ocr from PP-OCRv5 models converted for
//! ncnn:
//!
//!     ocr-pack <models folder> <pack file>
//!
//! The models folder holds one folder per model, as PaddleOCR names them,
//! each with `inference.ncnn.param`, `inference.ncnn.bin` and, for a
//! reading model, `inference.yml`. A reading model that is not there is
//! left out of the pack.

use std::path::Path;
use std::process::ExitCode;

use ai_ocr::list;
use ai_ocr::pack::Pack;

const FINDER: &str = "PP-OCRv5_mobile_det_onnx";
/// A script's name in the pack and its model's folder.
const READERS: [(&str, &str); 5] = [
    ("latin", "latin_PP-OCRv5_mobile_rec_onnx"),
    ("cyrillic", "cyrillic_PP-OCRv5_mobile_rec_onnx"),
    ("greek", "el_PP-OCRv5_mobile_rec_onnx"),
    ("chinese", "PP-OCRv5_mobile_rec_onnx"),
    ("korean", "korean_PP-OCRv5_mobile_rec_onnx"),
];

fn read(path: &Path) -> Result<Vec<u8>, String> {
    std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn make(models: &Path, to: &Path) -> Result<(), String> {
    let mut pack = Pack::default();
    pack.add("name", b"PP-OCRv5 mobile".to_vec());
    let finder = models.join(FINDER);
    pack.add("det.param", read(&finder.join("inference.ncnn.param"))?);
    pack.add("det.bin", read(&finder.join("inference.ncnn.bin"))?);
    println!("text lines: {FINDER}");
    for (script, folder) in READERS {
        let from = models.join(folder);
        if !from.join("inference.ncnn.param").is_file() {
            println!("{script}: not there, left out");
            continue;
        }
        let yml = String::from_utf8(read(&from.join("inference.yml"))?)
            .map_err(|_| format!("{folder}: inference.yml is not text"))?;
        let characters = list::from_yml(&yml).map_err(|e| format!("{folder}: {e}"))?;
        pack.add(
            &format!("{script}.param"),
            read(&from.join("inference.ncnn.param"))?,
        );
        pack.add(
            &format!("{script}.bin"),
            read(&from.join("inference.ncnn.bin"))?,
        );
        pack.add(
            &format!("{script}.dict"),
            characters.join("\n").into_bytes(),
        );
        println!("{script}: {folder}, {} characters", characters.len());
    }
    let bytes = pack.write();
    std::fs::write(to, &bytes).map_err(|e| format!("{}: {e}", to.display()))?;
    println!("{}: {} MB", to.display(), bytes.len() / (1024 * 1024));
    Ok(())
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [models, to] = args.as_slice() else {
        eprintln!("ocr-pack <models folder> <pack file>");
        return ExitCode::from(2);
    };
    match make(Path::new(models), Path::new(to)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("{why}");
            ExitCode::FAILURE
        }
    }
}
