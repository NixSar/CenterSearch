//! Tests with the real models, on this computer's GPU. They need
//! the model file (docs/building.md) and the fonts in
//! `C:\Windows\Fonts`, so they run only when asked for:
//! `cargo test -p ai-ocr --release -- --ignored --nocapture`.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Instant;

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};
use image::{Rgb, RgbImage};

use crate::engine::{Engine, page};
use crate::pack::Pack;
use crate::script::{Script, Scripts};

/// A folder of the OCR test files.
fn ocr_files(name: &str) -> std::path::PathBuf {
    test_folders::small().join("ocr").join(name)
}

fn engine(gpu: bool) -> Engine {
    let bytes = std::fs::read(test_folders::ocr_models()).expect("the model pack");
    Engine::load(&Pack::read(&bytes).unwrap(), gpu).unwrap()
}

fn font(file: &str) -> FontVec {
    let bytes = std::fs::read(Path::new(r"C:\Windows\Fonts").join(file)).expect(file);
    FontVec::try_from_vec(bytes).unwrap()
}

/// Draws text lines, black on white, one under the other.
fn draw(font: &FontVec, size: f32, lines: &[&str]) -> RgbImage {
    let scaled = font.as_scaled(PxScale::from(size));
    let row = (size * 1.6) as u32;
    let width = lines
        .iter()
        .map(|line| {
            line.chars()
                .map(|c| scaled.h_advance(font.glyph_id(c)))
                .sum::<f32>()
        })
        .fold(0.0, f32::max) as u32
        + 80;
    let mut picture = RgbImage::from_pixel(width, row * lines.len() as u32 + 60, Rgb([255; 3]));
    for (i, line) in lines.iter().enumerate() {
        let (mut x, y) = (40.0, 30.0 + i as f32 * row as f32 + scaled.ascent());
        for c in line.chars() {
            let glyph = font
                .glyph_id(c)
                .with_scale_and_position(size, ab_glyph::point(x, y));
            x += scaled.h_advance(glyph.id);
            let Some(outline) = font.outline_glyph(glyph) else {
                continue;
            };
            let bounds = outline.px_bounds();
            outline.draw(|gx, gy, cover| {
                let (px, py) = (
                    bounds.min.x as i64 + gx as i64,
                    bounds.min.y as i64 + gy as i64,
                );
                if px >= 0
                    && py >= 0
                    && (px as u32) < picture.width()
                    && (py as u32) < picture.height()
                {
                    let pixel = picture.get_pixel_mut(px as u32, py as u32);
                    let ink = (255.0 * (1.0 - cover)) as u8;
                    pixel.0 = pixel.0.map(|v| v.min(ink));
                }
            });
        }
    }
    picture
}

/// The share of `want`'s characters that `got` has in the right place:
/// 1 less the edit distance over the length.
fn alike(want: &str, got: &str) -> f32 {
    let (a, b): (Vec<char>, Vec<char>) = (want.chars().collect(), got.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for i in 1..=a.len() {
        let mut before = row[0];
        row[0] = i;
        for j in 1..=b.len() {
            let now = row[j];
            row[j] = (before + usize::from(a[i - 1] != b[j - 1]))
                .min(row[j] + 1)
                .min(row[j - 1] + 1);
            before = now;
        }
    }
    1.0 - row[b.len()] as f32 / a.len().max(1) as f32
}

/// The texts the test images hold: script, font file, lines.
const TEXTS: [(Script, &str, &[&str]); 6] = [
    (
        Script::Latin,
        "arial.ttf",
        &[
            "The quick brown fox jumps over the lazy dog",
            "Invoice number 2048 of 17 March 2025",
        ],
    ),
    (
        Script::Latin,
        "times.ttf",
        &[
            "Příliš žluťoučký kůň úpěl v lese",
            "Čtyři děti šly domů přes řeku",
        ],
    ),
    (
        Script::Cyrillic,
        "arial.ttf",
        &[
            "Љубазни фењерџија чађавог лица",
            "Брза смеђа лисица прескаче пса",
        ],
    ),
    (
        Script::Greek,
        "arial.ttf",
        &[
            "Γρήγορη καφέ αλεπού πηδάει πάνω",
            "Καλημέρα σε όλους τους φίλους",
        ],
    ),
    (
        Script::Chinese,
        "msyh.ttc",
        &["我们今天去公园散步", "这个图书馆有很多书"],
    ),
    (
        Script::Korean,
        "malgun.ttf",
        &["오늘은 날씨가 정말 좋습니다", "도서관에서 책을 읽었습니다"],
    ),
];

#[test]
#[ignore = "needs the model pack and the GPU"]
fn the_graphics_card_is_found() {
    let (name, memory) = crate::sys::ncnn::gpu().expect("a GPU");
    println!("GPU: {name}, {memory} MB");
    assert!(!name.is_empty() && memory > 0);
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn each_script_is_read_and_told_apart() {
    let engine = engine(true);
    std::fs::create_dir_all(ocr_files("images")).unwrap();
    let (mut sum, mut count) = (0.0, 0);
    for (n, (script, file, lines)) in TEXTS.iter().enumerate() {
        let picture = draw(&font(file), 40.0, lines);
        picture
            .save(ocr_files("images").join(format!("text-{n}.png")))
            .unwrap();
        let found = engine
            .read(&picture, &Scripts::default(), &|| false)
            .unwrap();
        let got = page(&found, 1 << 20);
        let score = alike(&lines.join("\n"), &got);
        let scripts: Vec<Script> = found.iter().map(|f| f.script).collect();
        println!("{script:?} {file}: {score:.3} {scripts:?}\n{got}");
        sum += score;
        count += 1;
        assert!(score >= 0.9, "{script:?}: {got}");
    }
    println!("mean accuracy: {:.3}", sum / count as f32);
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn each_model_alone_reads_its_own_script() {
    let engine = engine(true);
    for (script, file, lines) in TEXTS {
        let mut only = Scripts {
            auto: false,
            ..Scripts::default()
        };
        only.uses[Script::ALL.iter().position(|s| *s == script).unwrap()] =
            crate::script::Use::Always;
        let picture = draw(&font(file), 40.0, lines);
        let found = engine.read(&picture, &only, &|| false).unwrap();
        let sure: Vec<f32> = found.iter().map(|f| f.sure).collect();
        let got = page(&found, 1 << 20);
        println!("{script:?} alone: {sure:?}\n{got}");
        assert!(alike(&lines.join("\n"), &got) >= 0.9, "{script:?}: {got}");
    }
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn lines_side_by_side_are_read_like_lines_alone() {
    use crate::{engine::in_reading_order, lines, read};
    let engine = engine(true);
    for (script, file, texts) in TEXTS {
        let many: Vec<&str> = texts.iter().cycle().take(12).copied().collect();
        let picture = draw(&font(file), 28.0, &many);
        let map = engine.finder.run(&lines::input(&picture)).unwrap();
        let mut found = lines::find(&map, (picture.width(), picture.height()));
        in_reading_order(&mut found);
        let pieces: Vec<RgbImage> = found
            .iter()
            .map(|l| lines::cut(&picture, l, 48, 1536))
            .collect();
        let strip = read::strip(&pieces.iter().collect::<Vec<_>>());
        let mut row = Vec::new();
        for (s, net, list) in &engine.readers {
            net.run(&strip.input).unwrap();
            let t = Instant::now();
            let answer = net.run(&strip.input).unwrap();
            let run = t.elapsed();
            let read = read::texts(&answer, list, strip.input.width, &strip.spans).unwrap();
            let sure = read.iter().map(|r| r.1).sum::<f32>() / read.len() as f32;
            let got: Vec<&str> = read.iter().map(|r| r.0.as_str()).collect();
            row.push(format!("{s:?} {sure:.3} {run:.1?}"));
            if *s == script {
                let score = alike(&many.join("\n"), &got.join("\n"));
                println!(
                    "{script:?} strip of {} lines, {} wide: {score:.3}",
                    pieces.len(),
                    strip.input.width
                );
                assert!(score >= 0.9, "{got:?}");
            }
        }
        println!("  {}", row.join(", "));
    }
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn a_picture_with_several_scripts_is_read_line_by_line() {
    let engine = engine(true);
    let parts: Vec<RgbImage> = TEXTS
        .iter()
        .map(|(_, file, lines)| draw(&font(file), 36.0, lines))
        .collect();
    let width = parts.iter().map(RgbImage::width).max().unwrap();
    let mut picture = RgbImage::from_pixel(
        width,
        parts.iter().map(RgbImage::height).sum(),
        Rgb([255; 3]),
    );
    let mut top = 0;
    for part in &parts {
        image::imageops::replace(&mut picture, part, 0, i64::from(top));
        top += part.height();
    }
    picture
        .save(ocr_files("images").join("several-scripts.png"))
        .unwrap();
    let found = engine
        .read(&picture, &Scripts::default(), &|| false)
        .unwrap();
    let got = page(&found, 1 << 20);
    let want: Vec<String> = TEXTS.iter().map(|t| t.2.join("\n")).collect();
    let scripts: Vec<Script> = found.iter().map(|f| f.script).collect();
    let score = alike(&want.join("\n"), &got);
    println!("several scripts: {score:.3} {scripts:?}\n{got}");
    assert!(score >= 0.95, "{got}");
    let mut expected = Vec::new();
    for (script, _, lines) in TEXTS {
        expected.extend(std::iter::repeat_n(script, lines.len()));
    }
    // English is read alike by every model; the other lines by their own.
    assert_eq!(scripts[2..], expected[2..]);
}

/// A picture many times as tall as wide, as of a whole web page, is read
/// like one of a usual shape, no line lost or read twice.
#[test]
#[ignore = "needs the model pack and the GPU"]
fn a_very_tall_picture_is_read() {
    let engine = engine(true);
    let want: Vec<String> = (0..440)
        .map(|n| format!("Row number {n} of the page"))
        .collect();
    let rows: Vec<&str> = want.iter().map(String::as_str).collect();
    let picture = draw(&font("arial.ttf"), 26.0, &rows);
    assert!(picture.height() > 10 * picture.width());
    // Looked at as a whole its lines are lost: that is what the parts are for.
    let whole = engine.finder.run(&crate::lines::input(&picture)).unwrap();
    let lines = crate::lines::find(&whole, (picture.width(), picture.height()));
    println!("as a whole: {} lines", lines.len());
    assert!(lines.len() < rows.len() / 2);
    let found = engine
        .read(&picture, &Scripts::default(), &|| false)
        .unwrap();
    let got = page(&found, 1 << 20);
    let right = alike(&want.join("\n"), &got);
    println!("tall: {} lines, {right:.3} right", found.len());
    for line in found.iter().filter(|f| !want.contains(&f.text)) {
        println!("  {:?} {:?}", line.text, line.line);
    }
    assert_eq!(found.len(), rows.len());
    assert!(right >= 0.98, "{got}");
}

/// One or two characters on a line of their own, as page and row numbers,
/// are read beside whole lines, upright.
#[test]
#[ignore = "needs the model pack and the GPU"]
fn lines_of_one_or_two_characters_are_read() {
    let engine = engine(true);
    let rows = [
        "Invoice number 2048 of 17 March 2025",
        "7",
        "42",
        "The total amount is due",
        "A",
    ];
    let picture = draw(&font("arial.ttf"), 40.0, &rows);
    let found = engine
        .read(&picture, &Scripts::default(), &|| false)
        .unwrap();
    let got = page(&found, 1 << 20);
    println!("short: {:.3} right\n{got}", alike(&rows.join("\n"), &got));
    assert_eq!(got, rows.join("\n"));
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn a_turned_line_is_read() {
    let engine = engine(true);
    let straight = draw(&font("arial.ttf"), 40.0, &["Turned text is read as well"]);
    let turned = image::imageops::rotate90(&straight);
    let found = engine
        .read(&turned, &Scripts::default(), &|| false)
        .unwrap();
    let got = page(&found, 1 << 20);
    assert!(alike("Turned text is read as well", &got) >= 0.9, "{got}");
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn speed_on_the_gpu_and_the_cpu() {
    for gpu in [true, false] {
        let engine = engine(gpu);
        let on = if gpu { "GPU" } else { "CPU" };
        let rounds = if gpu { 5 } else { 1 };
        let (mut images, mut seconds) = (0.0, 0.0);
        for (script, file, lines) in TEXTS {
            let many: Vec<&str> = lines.iter().cycle().take(12).copied().collect();
            let picture = draw(&font(file), 28.0, &many);
            // The first run builds the card's programs; it is not counted.
            engine
                .read(&picture, &Scripts::default(), &|| false)
                .unwrap();
            let start = Instant::now();
            for _ in 0..rounds {
                assert_eq!(
                    engine
                        .read(&picture, &Scripts::default(), &|| false)
                        .unwrap()
                        .len(),
                    12
                );
            }
            let took = start.elapsed().as_secs_f32();
            println!(
                "{on}, {script:?} {file}: {:.1} images/s",
                rounds as f32 / took
            );
            images += rounds as f32;
            seconds += took;
        }
        println!("{on}: {:.1} images/s, 12 lines an image", images / seconds);
    }
}

#[test]
#[ignore = "needs the model pack and the GPU"]
fn weights_that_end_early_are_refused() {
    let pack = Pack::read(&std::fs::read(test_folders::ocr_models()).unwrap()).unwrap();
    let (param, weights) = (
        pack.text("det.param").unwrap(),
        pack.bytes("det.bin").unwrap(),
    );
    assert!(crate::sys::ncnn::Net::load(param, &weights[..weights.len() / 2], false).is_err());
    assert!(crate::sys::ncnn::Net::load(param, &[], false).is_err());
    assert!(crate::sys::ncnn::Net::load(param, weights, false).is_ok());
}

/// The sample files with this ending, by name.
fn samples(ending: &str) -> Vec<std::path::PathBuf> {
    let mut found: Vec<_> = std::fs::read_dir(ocr_files("samples"))
        .expect("the samples folder")
        .filter_map(|entry| Some(entry.ok()?.path()))
        .filter(|path| {
            path.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case(ending))
        })
        .collect();
    found.sort();
    assert!(!found.is_empty(), "no .{ending} sample");
    found
}

fn decoded(path: &Path) -> RgbImage {
    let ending = path.extension().unwrap().to_string_lossy().to_lowercase();
    let start = Instant::now();
    let picture = crate::decode::decode(&std::fs::read(path).unwrap(), &ending).unwrap();
    println!(
        "{}: {}x{} in {:.0?}",
        path.file_name().unwrap().to_string_lossy(),
        picture.width(),
        picture.height(),
        start.elapsed()
    );
    picture
}

#[test]
#[ignore = "needs the sample files"]
fn raw_samples_give_the_cameras_own_picture() {
    for path in samples("arw") {
        let picture = decoded(&path);
        assert!(picture.width() >= 1000 && picture.height() >= 600);
    }
}

/// How far two pictures of the same size are apart: the mean difference
/// of their brightness, on small copies.
fn apart(a: &RgbImage, b: &RgbImage) -> f32 {
    let small = |p: &RgbImage| image::imageops::thumbnail(&image::imageops::grayscale(p), 256, 256);
    let (a, b) = (small(a), small(b));
    let sum: u64 = a
        .pixels()
        .zip(b.pixels())
        .map(|(a, b)| u64::from(a.0[0].abs_diff(b.0[0])))
        .sum();
    sum as f32 / (256.0 * 256.0)
}

#[test]
#[ignore = "needs the sample files"]
fn avif_and_heic_samples_give_the_same_picture() {
    for avif in samples("avif") {
        let heic = avif.with_extension("heic");
        let (a, h) = (decoded(&avif), decoded(&heic));
        assert!(a.width() >= 1000 && a.height() >= 600);
        assert_eq!((a.width(), a.height()), (h.width(), h.height()));
        let far = apart(&a, &h);
        println!("apart by {far:.2} of 255");
        assert!(far < 4.0, "{far}");
    }
}

/// A page of a test PDF: `Ok` lines are text, `Err` lines one picture.
type Page<'a> = Result<&'a [&'a str], &'a [&'a str]>;

/// Makes a PDF of A4 pages: `Ok` lines become a page of text, `Err` lines
/// a page that is one picture of the lines, as a scanner makes it.
fn pdf(library: &pdfium_render::prelude::Pdfium, pages: &[Page]) -> Vec<u8> {
    use pdfium_render::prelude::*;
    let mut document = library.create_new_pdf().unwrap();
    let letters = document.fonts_mut().helvetica();
    let arial = font("arial.ttf");
    for lines in pages {
        let mut page = document
            .pages_mut()
            .create_page_at_end(PdfPagePaperSize::a4())
            .unwrap();
        match lines {
            Ok(lines) => {
                for (row, line) in lines.iter().enumerate() {
                    let y = PdfPoints::new(780.0 - 24.0 * row as f32);
                    page.objects_mut()
                        .create_text_object(
                            PdfPoints::new(50.0),
                            y,
                            line,
                            letters,
                            PdfPoints::new(14.0),
                        )
                        .unwrap();
                }
            }
            Err(lines) => {
                let scan = image::DynamicImage::ImageRgb8(draw(&arial, 40.0, lines));
                let height = 500.0 * scan.height() as f32 / scan.width() as f32;
                page.objects_mut()
                    .create_image_object(
                        PdfPoints::new(50.0),
                        PdfPoints::new(780.0 - height),
                        &scan,
                        Some(PdfPoints::new(500.0)),
                        Some(PdfPoints::new(height)),
                    )
                    .unwrap();
            }
        }
    }
    document.save_to_bytes().unwrap()
}

/// A PDF of three pages of text whose second page is missing.
fn pdf_without_its_second_page() -> Vec<u8> {
    let mut pdf = String::from(
        "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n\
         2 0 obj<</Type/Pages/Kids[3 0 R 9 0 R 4 0 R]/Count 3>>endobj\n\
         5 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\n",
    );
    for (page, content, text) in [
        (3, 6, "The first page is here"),
        (4, 7, "The third page is here"),
    ] {
        let draw = format!("BT /F1 14 Tf 50 700 Td ({text}) Tj ET");
        pdf += &format!(
            "{page} 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]\
             /Resources<</Font<</F1 5 0 R>>>>/Contents {content} 0 R>>endobj\n\
             {content} 0 obj<</Length {}>>stream\n{draw}\nendstream endobj\n",
            draw.len()
        );
    }
    pdf += "trailer<</Root 1 0 R>>\n%%EOF\n";
    pdf.into_bytes()
}

#[test]
#[ignore = "needs the PDF library"]
fn a_page_that_cannot_be_read_is_passed_over_and_each_page_is_a_step() {
    let bytes = pdf_without_its_second_page();
    let steps = std::cell::Cell::new(0);
    let step = || steps.set(steps.get() + 1);
    let read = crate::pdf::read(pdfium(), &bytes, 1000, &|| false, &step, &mut |_| {
        Ok(String::new())
    });
    assert_eq!(
        read.unwrap(),
        (
            "The first page is here\n\nThe third page is here".into(),
            false
        )
    );
    assert_eq!(steps.get(), 3);
}

/// The PDF library, which one program loads once.
fn pdfium() -> &'static crate::pdf::Library {
    const FOLDER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/pdfium/bin");
    static LIBRARY: OnceLock<crate::pdf::Library> = OnceLock::new();
    LIBRARY.get_or_init(|| crate::pdf::Library::at(Path::new(FOLDER)).unwrap())
}

#[test]
#[ignore = "needs the model pack, the PDF library and the fonts of Windows"]
fn pdfs_of_text_of_scans_and_of_both_are_read() {
    let first: &[&str] = &[
        "The quick brown fox jumps over the lazy dog",
        "Invoice number 2048 of 17 March 2025",
    ];
    let second: &[&str] = &[
        "Total amount due: 1,250.00 EUR",
        "Thank you for your business",
    ];
    let third: &[&str] = &[
        "Delivery address: 12 Harbour Street",
        "Payment within thirty days",
    ];
    let files: [(&str, Vec<Page>); 3] = [
        ("text.pdf", vec![Ok(first), Ok(second), Ok(third)]),
        ("scans.pdf", vec![Err(first), Err(second), Err(third)]),
        ("both.pdf", vec![Ok(first), Err(second), Ok(third)]),
    ];
    std::fs::create_dir_all(ocr_files("pdf")).unwrap();
    let library = pdfium();
    let made: Vec<(&str, Vec<u8>, usize)> = files
        .iter()
        .map(|(name, pages)| {
            (
                *name,
                pdf(&library.0, pages),
                pages.iter().filter(|p| p.is_err()).count(),
            )
        })
        .collect();
    let engine = engine(true);
    let want = [first, second, third]
        .map(|lines| lines.join("\n"))
        .join("\n\n");
    for (name, bytes, scans) in &made {
        std::fs::write(ocr_files("pdf").join(name), bytes).unwrap();
        assert_eq!(crate::decode::kind(bytes), crate::decode::Kind::Pdf);
        let mut drawn = 0;
        let start = Instant::now();
        let (text, _) =
            crate::pdf::read(library, bytes, 1 << 20, &|| false, &|| {}, &mut |picture| {
                drawn += 1;
                Ok(page(
                    &engine.read(picture, &Scripts::default(), &|| false)?,
                    1 << 20,
                ))
            })
            .unwrap();
        let right = alike(&want, &text);
        println!(
            "{name}: {drawn} pages drawn, {right:.3} right, {:.0?}",
            start.elapsed()
        );
        assert_eq!(drawn, *scans, "{name}");
        assert!(right >= 0.95, "{name}: {text:?}");
    }
    assert!(
        crate::pdf::read(
            library,
            b"%PDF-1.7\nnothing",
            100,
            &|| false,
            &|| {},
            &mut |_| Ok(String::new())
        )
        .is_err()
    );
}
