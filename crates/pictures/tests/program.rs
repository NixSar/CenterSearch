//! `centersearch-preview` as the window runs it: started on a real file,
//! asked, and ended. It opens no window.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use core_protocol::message::MarkTerm;
use core_protocol::sounds::{MUSIC_EXTENSIONS, MusicFacts};
use image::{Rgb, RgbImage};
use preview::{Ask, Page, Program, Source, Told};

const WAIT: Duration = Duration::from_secs(30);

/// The program and the PDF library in a folder of their own, once.
fn program() -> PathBuf {
    static PLACE: OnceLock<PathBuf> = OnceLock::new();
    PLACE
        .get_or_init(|| {
            let place = preview::place(&folder("program").join("me"));
            let to = place.parent().unwrap();
            fs::create_dir_all(to).unwrap();
            fs::copy(env!("CARGO_BIN_EXE_centersearch-preview"), &place).unwrap();
            let pdfium = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../third_party/pdfium");
            let library = if cfg!(windows) {
                "bin/pdfium.dll"
            } else {
                "lib/libpdfium.so"
            };
            let library = pdfium.join(library);
            fs::copy(&library, to.join(library.file_name().unwrap())).unwrap();
            for library in fs::read_dir(ffmpeg(LIBRARIES)).unwrap() {
                let library = library.unwrap().path();
                if library.extension().is_some_and(|e| e != "exe") {
                    fs::copy(&library, to.join(library.file_name().unwrap())).unwrap();
                }
            }
            place
        })
        .clone()
}

const LIBRARIES: &str = if cfg!(windows) {
    "win/bin"
} else {
    "linux/lib"
};

fn ffmpeg(part: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../third_party/ffmpeg")
        .join(part)
}

fn folder(name: &str) -> PathBuf {
    let folder = test_folders::small()
        .join("unit")
        .join("preview")
        .join(name);
    let _ = fs::remove_dir_all(&folder);
    fs::create_dir_all(&folder).unwrap();
    folder
}

struct Drawer(Program);

impl Drawer {
    fn open(file: &Path) -> Self {
        let program = Program::start(program(), || {});
        let ending = file.extension().unwrap().to_str().unwrap().to_owned();
        program.ask(Ask::Open {
            source: Source::Path(file.to_str().unwrap().to_owned()),
            ending,
        });
        Self(program)
    }

    fn next(&self) -> (Told, Vec<u8>) {
        let until = Instant::now() + WAIT;
        loop {
            if let Some(told) = self.0.told() {
                return told;
            }
            assert!(Instant::now() < until, "no answer");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn show(&self, page: Page) {
        self.0.ask(Ask::Show {
            page,
            width: 600,
            height: 800,
            as_jpeg: false,
        });
    }
}

/// A PDF of these pages: each its text rows, or drawn lines without text
/// (`None`), or nothing at all (an empty list).
fn pdf(pages: &[Option<&[&str]>], turn: u32) -> Vec<u8> {
    let mut objects = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_owned(),
    ];
    let mut kids = String::new();
    for rows in pages {
        let content = match rows {
            None => "2 w 100 700 m 400 700 l 400 600 l S".to_owned(),
            Some(rows) => rows
                .iter()
                .enumerate()
                .map(|(i, row)| format!("BT /F1 24 Tf 72 {} Td ({row}) Tj ET\n", 700 - 40 * i))
                .collect(),
        };
        let page = objects.len() + 1;
        kids.push_str(&format!("{page} 0 R "));
        objects.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {turn} \
             /Resources << /Font << /F1 3 0 R >> >> /Contents {} 0 R >>",
            page + 1
        ));
        objects.push(format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ));
    }
    objects[1] = format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", pages.len());
    let mut file = "%PDF-1.7\n".to_owned();
    let mut at = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        at.push(file.len());
        file.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
    }
    let table = file.len();
    file.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1));
    for at in &at {
        file.push_str(&format!("{at:010} 00000 n \n"));
    }
    file.push_str(&format!(
        "trailer << /Size {} /Root 1 0 R >>\nstartxref\n{table}\n%%EOF",
        at.len() + 1
    ));
    file.into_bytes()
}

fn invoice() -> Vec<MarkTerm> {
    vec![MarkTerm {
        text: "invoice".into(),
        case: false,
        accents: false,
    }]
}

#[test]
fn an_image_is_drawn_to_fit_and_drawn_again_for_another_size() {
    let file = folder("image").join("blue.png");
    RgbImage::from_pixel(1200, 400, Rgb([10, 20, 200]))
        .save(&file)
        .unwrap();
    let drawer = Drawer::open(&file);
    assert_eq!(drawer.next().0, Told::Opened { pages: 0 });
    drawer.show(Page::FirstMatch);
    let (told, pixels) = drawer.next();
    let Told::Picture { width, height, .. } = told else {
        panic!("{told:?}");
    };
    assert_eq!((width, height), (600, 200));
    assert_eq!(pixels.len(), 600 * 200 * 3);
    assert_eq!(pixels[..3], [10, 20, 200]);
    drawer.0.ask(Ask::Show {
        page: Page::Number(0),
        width: 300,
        height: 300,
        as_jpeg: true,
    });
    let (told, jpeg) = drawer.next();
    assert!(matches!(
        told,
        Told::Picture {
            width: 300,
            height: 100,
            ..
        }
    ));
    assert_eq!(&jpeg[..2], [0xFF, 0xD8]);
}

#[test]
fn a_pdf_opens_at_the_first_match_with_the_words_marked() {
    let file = folder("pdf").join("three.pdf");
    let pages: [Option<&[&str]>; 4] = [
        Some(&["A first page without the word"]),
        Some(&[]),
        Some(&["The second page has", "an Invoice and one invoice more"]),
        None,
    ];
    fs::write(&file, pdf(&pages, 0)).unwrap();
    let drawer = Drawer::open(&file);
    // The stored text: page 1, page 3, and what was read from page 4. The
    // empty page made no part.
    drawer.0.ask(Ask::Find {
        terms: invoice(),
        parts: vec![1, 2],
        of: 3,
        pages: true,
    });
    drawer.show(Page::FirstMatch);
    assert_eq!(drawer.next().0, Told::Opened { pages: 4 });
    let (mut last, mut shown) = (None, None);
    while last.is_none() || shown.is_none() {
        match drawer.next() {
            (
                Told::Found {
                    found,
                    scans,
                    done: true,
                },
                _,
            ) => last = Some((found, scans)),
            (Told::Found { .. }, _) => {}
            (told @ Told::Picture { .. }, pixels) => shown = Some((told, pixels)),
            other => panic!("{:?}", other.0),
        }
    }
    assert_eq!(last.unwrap(), (vec![2], vec![3]));
    let (told, pixels) = shown.unwrap();
    let Told::Picture {
        page,
        width,
        height,
        marks,
    } = told
    else {
        unreachable!();
    };
    assert_eq!((page, width, height), (2, 600, 776));
    assert_eq!(pixels.len(), 600 * 776 * 3);
    assert_eq!(marks.len(), 2, "{marks:?}");
    // The second row, 660 points from the bottom of 792.
    for mark in &marks {
        let foot = mark.y + mark.height;
        assert!((0.15..0.19).contains(&foot), "{mark:?}");
        assert!((0.08..0.2).contains(&mark.width), "{mark:?}");
    }
    assert!(marks[0].x < marks[1].x);
}

#[test]
fn a_blank_scan_before_the_match_does_not_hide_the_scanned_page() {
    let file = folder("blank").join("blank.pdf");
    fs::write(
        &file,
        pdf(&[None, Some(&["words of the page itself"]), None, None], 0),
    )
    .unwrap();
    let find = |of| {
        let drawer = Drawer::open(&file);
        drawer.0.ask(Ask::Find {
            terms: invoice(),
            parts: vec![of - 1],
            of,
            pages: true,
        });
        loop {
            if let (
                Told::Found {
                    scans, done: true, ..
                },
                _,
            ) = drawer.next()
            {
                return scans;
            }
        }
    };
    assert_eq!(find(4), [3]);
    // One of the scans gave no text, so any from there on may be the one.
    assert_eq!(find(3), [2, 3]);
}

#[test]
fn marks_are_on_the_words_of_a_turned_page() {
    let file = folder("turned").join("turned.pdf");
    fs::write(&file, pdf(&[Some(&["invoice"])], 90)).unwrap();
    let drawer = Drawer::open(&file);
    drawer.0.ask(Ask::Find {
        terms: invoice(),
        parts: vec![],
        of: 0,
        pages: false,
    });
    drawer.show(Page::Number(0));
    assert_eq!(drawer.next().0, Told::Opened { pages: 1 });
    let (told, pixels) = drawer.next();
    let Told::Picture {
        width,
        height,
        marks,
        ..
    } = told
    else {
        panic!("{told:?}");
    };
    assert!(width > height);
    assert_eq!(marks.len(), 1, "{marks:?}");
    // The dark points of the page are the word: all are inside the mark.
    let m = &marks[0];
    let mut dark = 0;
    for (i, point) in pixels.chunks(3).enumerate() {
        if point[0] < 100 {
            dark += 1;
            let x = (i as u32 % width) as f32 / width as f32;
            let y = (i as u32 / width) as f32 / height as f32;
            assert!(x >= m.x - 0.01 && x <= m.x + m.width + 0.01, "{x} {m:?}");
            assert!(y >= m.y - 0.01 && y <= m.y + m.height + 0.01, "{y} {m:?}");
        }
    }
    assert!(dark > 50);
}

#[test]
fn a_page_is_drawn_finely_for_reading() {
    let file = folder("fine").join("fine.pdf");
    fs::write(&file, pdf(&[None], 0)).unwrap();
    let drawer = Drawer::open(&file);
    drawer.0.ask(Ask::ForReading { page: 0 });
    assert_eq!(drawer.next().0, Told::Opened { pages: 1 });
    let (told, bmp) = drawer.next();
    assert!(
        matches!(
            told,
            Told::Picture {
                width: 1700,
                height: 2200,
                ..
            }
        ),
        "{told:?}"
    );
    assert_eq!(&bmp[..2], b"BM");
}

#[test]
fn a_file_that_cannot_be_shown_says_why() {
    let folder = folder("bad");
    for (name, bytes, why) in [
        ("bad.jpg", &b"no picture"[..], "damaged"),
        ("bad.pdf", &b"%PDF-1.7\nnothing"[..], "damaged"),
    ] {
        let file = folder.join(name);
        fs::write(&file, bytes).unwrap();
        let drawer = Drawer::open(&file);
        let (told, _) = drawer.next();
        assert!(
            matches!(&told, Told::Failed(w) if w.contains(why)),
            "{told:?}"
        );
    }
    let drawer = Drawer::open(&folder.join("gone.jpg"));
    assert!(matches!(drawer.next().0, Told::Failed(_)));
}

#[test]
fn dropped_the_program_ends_and_lets_go_of_the_file() {
    let file = folder("dropped").join("large.png");
    RgbImage::from_pixel(6000, 6000, Rgb([1, 2, 3]))
        .save(&file)
        .unwrap();
    for wait in [0, 5, 60] {
        let drawer = Drawer::open(&file);
        std::thread::sleep(Duration::from_millis(wait));
        let start = Instant::now();
        drop(drawer);
        assert!(start.elapsed() < Duration::from_millis(500), "{wait}");
    }
    // Windows: a file still held cannot be removed.
    let until = Instant::now() + Duration::from_secs(5);
    while fs::remove_file(&file).is_err() {
        assert!(Instant::now() < until, "the file is still held");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_text_file_of_any_size_is_there_at_once_and_read_in_parts() {
    let folder = folder("text");
    let file = folder.join("large.log");
    let line = "2026-12-23 reçu payé\n";
    let text = line.repeat(64 * 1024 * 1024 / line.len());
    fs::write(&file, &text).unwrap();
    let drawer = Drawer::open(&file);
    let (Told::Text { parts, markdown }, _) = drawer.next() else {
        panic!("not text");
    };
    assert_eq!(parts as usize, text.len().div_ceil(32 * 1024));
    assert!(!markdown);
    drawer.0.ask(Ask::Text { part: parts - 1 });
    let (told, bytes) = drawer.next();
    assert_eq!(told, Told::TextPart { part: parts - 1 });
    assert!(String::from_utf8(bytes).unwrap().ends_with("reçu payé"));
    // As a whole it is too large.
    drawer.0.ask(Ask::WholeText);
    assert_eq!(drawer.next().0, Told::TextPart { part: 0 });

    // The first part with a match is told, or that there is none.
    let mut marked = text.clone().into_bytes();
    let place = 200 * 32 * 1024 + 9000;
    let at = place + marked[place..].iter().position(|b| *b == b'\n').unwrap();
    marked.splice(at..at, *b" Invoice");
    let other = folder.join("marked.log");
    fs::write(&other, &marked).unwrap();
    for (file, found) in [(&other, vec![200]), (&file, Vec::new())] {
        let drawer = Drawer::open(file);
        drawer.next();
        drawer.0.ask(Ask::Find {
            terms: invoice(),
            parts: Vec::new(),
            of: 0,
            pages: true,
        });
        let told = Told::Found {
            found,
            scans: Vec::new(),
            done: true,
        };
        assert_eq!(drawer.next().0, told);
    }
    fs::remove_file(&other).unwrap();

    // One of 1 GB; the system answers for the part never written.
    let huge = fs::OpenOptions::new().write(true).open(&file).unwrap();
    huge.set_len(1 << 30).unwrap();
    let since = Instant::now();
    let drawer = Drawer::open(&file);
    drawer.next();
    drawer.0.ask(Ask::Text { part: 0 });
    assert_eq!(drawer.next().0, Told::TextPart { part: 0 });
    let took = since.elapsed();
    eprintln!("first part of 1 GB: {took:?}");
    if !cfg!(debug_assertions) {
        assert!(took < Duration::from_millis(200), "{took:?}");
    }
    drop(drawer);
    fs::remove_file(&file).unwrap();
}

#[test]
fn a_markdown_file_is_told_as_blocks_and_other_contents_are_not_text() {
    let folder = folder("markdown");
    let file = folder.join("notes.MD");
    fs::write(&file, "# Title\n\n[a](https://example.org)\n").unwrap();
    let program = Program::start(program(), || {});
    program.ask(Ask::Open {
        source: Source::Path(file.to_str().unwrap().to_owned()),
        ending: "md".into(),
    });
    let drawer = Drawer(program);
    let opened = Told::Text {
        parts: 1,
        markdown: true,
    };
    assert_eq!(drawer.next().0, opened);
    drawer.0.ask(Ask::Markdown);
    let (told, bytes) = drawer.next();
    assert_eq!(told, Told::Markdown);
    let document: preview::markdown::Document = preview::unpack(&bytes).unwrap();
    assert_eq!(document.blocks.len(), 2);
    assert_eq!(document.links, ["https://example.org"]);
    drawer.0.ask(Ask::WholeText);
    assert_eq!(
        drawer.next().1,
        "# Title\n\n[a](https://example.org)".as_bytes()
    );

    let file = folder.join("a.bin");
    fs::write(&file, [0u8, 1, 2, 3]).unwrap();
    let drawer = Drawer::open(&file);
    assert_eq!(drawer.next().0, Told::NotText);
    // The program ends then, which is no fault of the file.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(drawer.0.told(), None);
}

/// A small video kept with the tests. In most, the picture grows lighter by
/// the second, from which its time is told.
fn video(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/videos")
        .join(name)
}

/// The time of such a picture, in milliseconds.
fn time_of(pixels: &[u8], seconds: u32) -> i64 {
    let sum: u64 = pixels.iter().map(|p| u64::from(*p)).sum();
    let light = sum as f64 / pixels.len() as f64 * 219.0 / 255.0;
    (light / f64::from(200 / seconds) * 1000.0) as i64
}

fn near(time: i64, expected: i64, off: i64) {
    assert!((time - expected).abs() <= off, "{time}, not {expected}");
}

fn shown(drawer: &Drawer) -> (u32, u32, Vec<u8>) {
    drawer.show(Page::FirstMatch);
    match drawer.next() {
        (Told::Picture { width, height, .. }, pixels) => (width, height, pixels),
        (told, _) => panic!("{told:?}"),
    }
}

#[test]
fn every_kind_of_video_shows_the_picture_from_a_tenth_into_it() {
    let mut files: Vec<_> = core_protocol::videos::VIDEO_EXTENSIONS
        .into_iter()
        .map(|ending| format!("kind.{ending}"))
        .collect();
    files.push("av1.mp4".into());
    std::thread::scope(|threads| {
        for part in files.chunks(5) {
            threads.spawn(move || {
                for name in part {
                    let file = video(name);
                    let drawer = Drawer::open(&file);
                    let (told, _) = drawer.next();
                    let Told::Video { facts, sound } = told else {
                        panic!("{name}: {told:?}");
                    };
                    assert_eq!(
                        (facts.width, facts.height, sound),
                        (160, 120, true),
                        "{name}"
                    );
                    near(facts.length as i64, 10_000, 300);
                    let (width, height, pixels) = shown(&drawer);
                    assert_eq!((width, height), (160, 120), "{name}");
                    let time = time_of(&pixels, 10);
                    assert!((700..=1300).contains(&time), "{name}: {time}");
                }
            });
        }
    });
}

/// What is told until a place in the video is reached: the pictures' times,
/// as told and as seen, and the sound.
fn played(drawer: &Drawer, seconds: u32) -> (Vec<(i64, i64)>, Vec<i16>, Told) {
    let (mut pictures, mut samples) = (Vec::new(), Vec::new());
    loop {
        match drawer.next() {
            (Told::Frame { at, .. }, pixels) => {
                pictures.push((at as i64, time_of(&pixels, seconds)));
            }
            (Told::Sound { .. }, bytes) => {
                samples.extend(
                    bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|s| i16::from_le_bytes(*s)),
                );
            }
            (told @ (Told::Ready { .. } | Told::Over { .. }), _) => {
                return (pictures, samples, told);
            }
            (told, _) => panic!("{told:?}"),
        }
    }
}

const ROOM: (u32, u32) = (160, 120);

fn go(drawer: &Drawer, run: u32, at: u64) {
    let (width, height) = ROOM;
    drawer.0.ask(Ask::Go {
        run,
        at,
        width,
        height,
    });
}

fn more(drawer: &Drawer, run: u32, until: u64) {
    let (width, height) = ROOM;
    let now = 0;
    drawer.0.ask(Ask::More {
        run,
        now,
        until,
        width,
        height,
    });
}

#[test]
fn a_video_is_played_from_any_place_with_its_sound() {
    // One key picture only: every place lies far from it.
    let file = video("one-key.mp4");
    let drawer = Drawer::open(&file);
    drawer.next();
    go(&drawer, 1, 5000);
    let (pictures, samples, told) = played(&drawer, 10);
    assert_eq!(
        told,
        Told::Ready {
            run: 1,
            until: 5000
        }
    );
    assert!(pictures.len() == 1 && samples.is_empty());
    near(pictures[0].1, 5000, 120);
    let mut heard = Vec::new();
    for until in [5200, 5400, 6000] {
        more(&drawer, 1, until);
        let (pictures, samples, told) = played(&drawer, 10);
        assert_eq!(told, Told::Ready { run: 1, until });
        for (at, seen) in &pictures {
            assert!(*at < until as i64);
            near(*seen, *at, 120);
        }
        assert!(pictures.len() >= 4, "{}", pictures.len());
        heard.extend(samples);
        // As much sound as there is time, left and right.
        assert_eq!(heard.len() as u64, (until - 5000) * 96);
    }
    // A tone of 440 turns a second passes zero 880 times.
    let left: Vec<i16> = heard.iter().step_by(2).copied().collect();
    let turns = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0)).count();
    near(turns as i64, 880, 15);
    // What was asked for an earlier run is not answered.
    go(&drawer, 2, 9800);
    more(&drawer, 1, 9900);
    played(&drawer, 10);
    more(&drawer, 2, 12_000);
    let (_, _, told) = played(&drawer, 10);
    let Told::Over { run: 2, at } = told else {
        panic!("{told:?}");
    };
    near(at as i64, 10_000, 100);
    // And back to the beginning.
    go(&drawer, 3, 0);
    let (pictures, _, _) = played(&drawer, 10);
    near(pictures[0].1, 0, 120);
}

#[test]
fn a_video_without_sound_a_turned_one_and_one_of_another_shape() {
    let plain = video("no-sound.mp4");
    let drawer = Drawer::open(&plain);
    assert!(matches!(drawer.next().0, Told::Video { sound: false, .. }));
    go(&drawer, 1, 0);
    played(&drawer, 4);
    more(&drawer, 1, 1000);
    let (pictures, samples, _) = played(&drawer, 4);
    assert!(pictures.len() > 20 && samples.is_empty());

    // Taken with the phone upright.
    let turned = video("turned.mp4");
    let drawer = Drawer::open(&turned);
    let (told, _) = drawer.next();
    assert!(matches!(told, Told::Video { facts, .. } if (facts.width, facts.height) == (120, 160)));
    let (width, height, _) = shown(&drawer);
    assert_eq!((width, height), (120, 160));

    let wide = video("wide.mkv");
    let (told, _) = Drawer::open(&wide).next();
    assert!(matches!(told, Told::Video { facts, .. } if (facts.width, facts.height) == (320, 120)));
}

#[test]
fn a_video_that_cannot_be_shown_says_why_and_a_ts_file_may_be_text() {
    let folder = folder("faults");
    let bytes = fs::read(video("plain.mkv")).unwrap();
    let why = |name: &str, bytes: &[u8]| {
        let file = folder.join(name);
        fs::write(&file, bytes).unwrap();
        let drawer = Drawer::open(&file);
        match drawer.next().0 {
            Told::Failed(why) => why,
            Told::Video { .. } => {
                drawer.show(Page::FirstMatch);
                match drawer.next().0 {
                    Told::Failed(why) => why,
                    _ => String::new(),
                }
            }
            told => panic!("{told:?}"),
        }
    };
    let damaged = "The file is damaged or incomplete.";
    assert_eq!(why("noise.mp4", &[7; 5000]), damaged);
    assert_eq!(why("empty.avi", &[]), damaged);
    // The beginning of one is enough for a picture.
    assert_eq!(why("cut.mkv", &bytes[..bytes.len() / 3]), "");
    let name = b"V_MPEG4/ISO/ASP";
    let at = bytes.windows(name.len()).position(|w| w == name).unwrap();
    let mut unknown = bytes.clone();
    unknown[at..at + name.len()].copy_from_slice(b"V_UNKNOWN/KIND1");
    assert_eq!(
        why("unknown.mkv", &unknown),
        "The file is in a format that is not supported."
    );
    // One with sound alone is music.
    let told = Drawer::open(&video("only-sound.mp4")).next().0;
    assert!(matches!(told, Told::Music { cover: false, .. }), "{told:?}");

    let code = folder.join("a.ts");
    fs::write(&code, "export const a = 1;\n").unwrap();
    assert!(matches!(Drawer::open(&code).next().0, Told::Text { .. }));
}

/// Run with `--release -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement of a few seconds, for a release build"]
fn a_large_video_is_made_faster_than_it_is_played() {
    // 1080p and 4K, each of 60 pictures a second.
    for name in ["large.mp4", "huge-av1.mp4"] {
        let file = video(name);
        // The first start of the copied program is checked by the system.
        let since = Instant::now();
        Drawer::open(&file).next();
        println!("{name}: first start {:?}", since.elapsed());
        let since = Instant::now();
        let drawer = Drawer::open(&file);
        drawer.next();
        println!("{name}: open after {:?}", since.elapsed());
        drawer.0.ask(Ask::Show {
            page: Page::FirstMatch,
            width: 900,
            height: 900,
            as_jpeg: false,
        });
        drawer.next();
        let first = since.elapsed();
        let (width, height) = (900, 900);
        let ask = |ask| drawer.0.ask(ask);
        ask(Ask::Go {
            run: 1,
            at: 0,
            width,
            height,
        });
        played(&drawer, 4);
        let since = Instant::now();
        let mut pictures = 0;
        for until in (150..=3000).step_by(150) {
            ask(Ask::More {
                run: 1,
                now: 0,
                until,
                width,
                height,
            });
            pictures += played(&drawer, 4).0.len();
        }
        let took = since.elapsed();
        println!(
            "{name}: picture after {first:?}, 3 s of video made in {took:?}, {pictures} pictures"
        );
        assert!(took < Duration::from_secs(3) && first < Duration::from_secs(1));
    }
}

/// Plays from the beginning to the end, a step at a time: the times of the
/// pictures, the samples and the end.
fn to_the_end(drawer: &Drawer, most: u64) -> (Vec<i64>, Vec<i16>, u64) {
    let (mut times, mut heard) = (Vec::new(), Vec::new());
    go(drawer, 1, 0);
    let mut until = 0;
    loop {
        let (pictures, samples, told) = played(drawer, 4);
        times.extend(pictures.iter().map(|(at, _)| *at));
        heard.extend(samples);
        if let Told::Over { at, .. } = told {
            return (times, heard, at);
        }
        assert!(until < most, "it does not end");
        until += 150;
        more(drawer, 1, until);
    }
}

#[test]
fn a_video_ends_when_its_sound_is_shorter_and_starts_later() {
    // Pictures of half a second, 3.5 s of them; a tone from 1 s to 2 s.
    let file = video("short-sound.mkv");
    let drawer = Drawer::open(&file);
    drawer.next();
    let (_, heard, end) = to_the_end(&drawer, 5000);
    near(end as i64, 3500, 60);
    // The sound is the clock: it goes on past the end.
    assert!(heard.len() as u64 / 96 >= end + 400, "{}", heard.len() / 96);
    let loud = |from: usize, to: usize| heard[from * 96..to * 96].iter().any(|s| *s != 0);
    assert!(!loud(0, 950) && loud(1050, 1950) && !loud(2100, 3500));
}

#[test]
fn a_recording_whose_times_start_again_is_played_through() {
    let folder = folder("again");
    let part = video("part.ts");
    let later = video("part-later.ts");
    let read = |file: &Path| fs::read(file).unwrap();
    for (name, second) in [("back.ts", &part), ("ahead.ts", &later)] {
        let file = folder.join(name);
        fs::write(&file, [read(&part), read(second)].concat()).unwrap();
        let drawer = Drawer::open(&file);
        drawer.next();
        let (times, heard, end) = to_the_end(&drawer, 6000);
        near(end as i64, 4000, 400);
        let steps = times.windows(2).map(|w| w[1] - w[0]);
        assert!(
            steps.clone().all(|step| (0..400).contains(&step)),
            "{name}: {times:?}"
        );
        assert!(times.len() > 60, "{name}: {}", times.len());
        let silent = heard[..3800 * 96]
            .chunks(960)
            .filter(|c| c.iter().all(|s| *s == 0));
        assert!(silent.count() < 40, "{name}");
    }
}

/// Run with `--release -- --ignored`.
#[test]
#[ignore = "makes a file of 100 MB"]
fn sound_that_cannot_be_read_does_not_stop_the_pictures() {
    let file = folder("bad-sound").join("a.mkv");
    // Its sound is all zeros, packed from 94 MB to 1.
    let packed = fs::File::open(video("bad-sound.mkv.gz")).unwrap();
    let mut whole = flate2::read::GzDecoder::new(packed);
    std::io::copy(&mut whole, &mut fs::File::create(&file).unwrap()).unwrap();
    let drawer = Drawer::open(&file);
    drawer.next();
    let (times, _, end) = to_the_end(&drawer, 152_000);
    near(end as i64, 150_000, 300);
    assert!(*times.last().unwrap() > 149_000, "{:?}", times.last());
}

/// Four seconds of a tone, of each kind of music.
fn music(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/music")
        .join(name)
}

fn is_music(drawer: &Drawer) -> (MusicFacts, bool) {
    match drawer.next().0 {
        Told::Music { facts, cover } => (facts, cover),
        told => panic!("{told:?}"),
    }
}

/// Plays from this place to the end: the sound, and where that is.
fn heard(drawer: &Drawer, run: u32, from: u64) -> (Vec<i16>, u64) {
    go(drawer, run, from);
    let (pictures, samples, told) = played(drawer, 1);
    assert!(pictures.is_empty() && samples.is_empty());
    assert_eq!(told, Told::Ready { run, until: from });
    let mut heard = Vec::new();
    let mut until = from;
    loop {
        until += 150;
        assert!(until < 20_000, "no end: {} samples", heard.len());
        more(drawer, run, until);
        let (pictures, samples, told) = played(drawer, 1);
        assert!(pictures.is_empty());
        heard.extend(samples);
        if let Told::Over { at, .. } = told {
            return (heard, at);
        }
        assert_eq!(told, Told::Ready { run, until });
        assert_eq!(heard.len() as u64, (until - from) * 96);
    }
}

#[test]
fn every_kind_of_music_tells_of_itself_and_is_played() {
    const FORMATS: [(&str, &str); 15] = [
        ("mp3", "MP3, 128 kb/s"),
        ("flac", "FLAC, 44.1 kHz, 16 bit"),
        ("wav", "PCM, 8 kHz, 16 bit"),
        ("aac", "AAC, "),
        ("m4a", "AAC, "),
        ("ogg", "Vorbis, "),
        ("opus", "Opus, "),
        ("wma", "WMA, 96 kb/s"),
        ("aiff", "PCM, 8 kHz, 16 bit"),
        ("ape", "Monkey's Audio, 8 kHz, 16 bit"),
        ("aif", "PCM, 8 kHz, 16 bit"),
        ("m4b", "ALAC, 44.1 kHz, 16 bit"),
        ("mka", "Opus, "),
        ("wv", "WavPack, 8 kHz, 16 bit"),
        ("mp2", "MP2, 128 kb/s"),
    ];
    let covers = ["mp3", "flac", "m4a"];
    let without_tags = ["aac", "mp2"];
    assert_eq!(FORMATS.map(|(ending, _)| ending), MUSIC_EXTENSIONS);
    std::thread::scope(|threads| {
        for part in FORMATS.chunks(4) {
            threads.spawn(move || {
                for (ending, format) in part {
                    let drawer = Drawer::open(&music(&format!("tone.{ending}")));
                    let (facts, cover) = is_music(&drawer);
                    let length = 3900..4200;
                    assert!(length.contains(&facts.length), "{ending}: {facts:?}");
                    assert!(facts.format.starts_with(format), "{ending}: {facts:?}");
                    if !without_tags.contains(ending) {
                        let names = [&facts.title, &facts.artist];
                        assert_eq!(names, ["Étude_rouge", "Ann_Test"], "{ending}");
                        // An AIFF file has no place for these but in an ID3 tag.
                        if *ending != "aif" {
                            let rest = [&facts.album, &facts.year];
                            assert_eq!(rest, ["Tones", "1998"], "{ending}");
                        }
                    }
                    assert_eq!(cover, covers.contains(ending), "{ending}");
                    if cover {
                        let (width, height, pixels) = shown(&drawer);
                        assert_eq!((width, height), (40, 30));
                        assert!(pixels[0] > 240 && pixels[1] < 15, "{:?}", &pixels[..3]);
                    }
                    // From the middle, then back from the beginning.
                    for (run, from) in [(1, 2500), (2, 0)] {
                        let (samples, end) = heard(&drawer, run, from);
                        near(end as i64, 4000, 150);
                        let seconds = (end - from) as f64 / 1000.0;
                        let left: Vec<i16> = samples.iter().step_by(2).copied().collect();
                        let turns = left.windows(2).filter(|w| (w[0] < 0) != (w[1] < 0));
                        let tone = turns.count() as f64 / seconds;
                        // The one made by hand is silent.
                        if *ending != "ape" {
                            assert!((tone - 880.0).abs() < 45.0, "{ending} {from}: {tone}");
                        }
                    }
                }
            });
        }
    });
}

#[test]
fn music_that_cannot_be_played_says_why_and_a_damaged_cover_is_left_out() {
    let folder = folder("music-faults");
    let open = |name: &str, bytes: &[u8]| {
        let file = folder.join(name);
        fs::write(&file, bytes).unwrap();
        Drawer::open(&file)
    };
    let damaged = Told::Failed("The file is damaged or incomplete.".into());
    let flac = fs::read(music("tone.flac")).unwrap();
    for (name, bytes) in [
        ("noise.mp3", &[7u8; 5000][..]),
        ("empty.wav", &[]),
        ("text.ogg", &b"only words here\n".repeat(200)),
        // Its beginning alone, without any sound.
        ("begins.flac", &flac[..60]),
    ] {
        assert_eq!(open(name, bytes).next().0, damaged, "{name}");
    }
    // The first half of one is played.
    let half = open("half.flac", &flac[..flac.len() / 2]);
    is_music(&half);
    let (_, end) = heard(&half, 1, 0);
    assert!((500..3900).contains(&end), "{end}");

    // A large tag before the sound, as a large cover makes it.
    for ending in ["flac", "aac"] {
        let size = 1_500_000u32;
        let mut bytes = b"ID3\x04\0\0".to_vec();
        bytes.extend([21, 14, 7, 0].map(|shift| (size >> shift & 0x7F) as u8));
        bytes.extend(vec![0; size as usize]);
        bytes.extend(fs::read(music(&format!("tone.{ending}"))).unwrap());
        let drawer = open(&format!("large.{ending}"), &bytes);
        is_music(&drawer);
        near(heard(&drawer, 1, 0).1 as i64, 4000, 150);
    }

    let mut bytes = fs::read(music("tone.mp3")).unwrap();
    let at = bytes.windows(4).position(|w| w == b"\x89PNG").unwrap();
    bytes[at + 20..at + 60].fill(0);
    let drawer = open("cover.mp3", &bytes);
    let (facts, cover) = is_music(&drawer);
    assert_eq!((facts.title.as_str(), cover), ("Étude_rouge", false));
    near(heard(&drawer, 1, 0).1 as i64, 4000, 150);
}

#[test]
fn a_photoshop_file_is_drawn_as_an_image_is() {
    let mut bytes = b"8BPS\0\x01\0\0\0\0\0\0\0\x03".to_vec();
    bytes.extend([600u32.to_be_bytes(), 1200u32.to_be_bytes()].concat());
    bytes.extend([0, 8, 0, 3]);
    // No table of colours, no resources, no layers; not packed.
    bytes.extend([0; 14]);
    for color in [200u8, 100, 50] {
        bytes.extend(vec![color; 1200 * 600]);
    }
    let file = folder("psd").join("a.psd");
    fs::write(&file, &bytes).unwrap();
    let drawer = Drawer::open(&file);
    assert_eq!(drawer.next().0, Told::Opened { pages: 0 });
    let (width, height, pixels) = shown(&drawer);
    assert_eq!(
        (width, height, &pixels[..3]),
        (600, 300, &[200, 100, 50][..])
    );
    fs::write(&file, &bytes[..5000]).unwrap();
    let why = Told::Failed("The image is damaged or incomplete.".into());
    assert_eq!(Drawer::open(&file).next().0, why);
}
