//! The preview pane through the service: what a file was found by, a
//! scanned page read again, and files of a paired machine. The test plugin
//! stands in for the OCR; `centersearch-preview` is the real program, built
//! first with `cargo build -p pictures`.

use core_protocol::message::{
    FileText, FoundBy, MAX_WHOLE_TEXT, PageMarks, PreviewPicture, PreviewView, SearchText,
    TrayRequest,
};

use super::*;

/// The preview program and the PDF library, in the setup's own folder.
pub(super) fn program(dir: &Path) -> PathBuf {
    let place = preview::place(&dir.join("me"));
    let name = place.file_name().unwrap();
    let exe = std::env::current_exe().unwrap();
    let built = exe
        .ancestors()
        .skip(1)
        .map(|d| d.join(name))
        .find(|p| p.is_file());
    let Some(built) = built else { return place };
    fs::create_dir_all(place.parent().unwrap()).unwrap();
    fs::copy(built, &place).unwrap();
    let pdfium = Path::new(env!("CARGO_MANIFEST_DIR")).join("../third_party/pdfium");
    let library = pdfium.join(if cfg!(windows) {
        "bin/pdfium.dll"
    } else {
        "lib/libpdfium.so"
    });
    if library.is_file() {
        let to = place.with_file_name(library.file_name().unwrap());
        fs::copy(library, to).unwrap();
    }
    place
}

/// The FFmpeg libraries beside the preview program in a setup's folder.
fn add_ffmpeg(program: &Path) {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../third_party/ffmpeg");
    let from = from.join(if cfg!(windows) {
        "win/bin"
    } else {
        "linux/lib"
    });
    for name in ["avutil", "swresample", "avcodec", "avformat", "swscale"] {
        let mut files = fs::read_dir(&from).unwrap().map(|f| f.unwrap().path());
        let library = files.find(|f| f.file_name().unwrap().to_string_lossy().contains(name));
        let library = library.unwrap();
        fs::copy(
            &library,
            program.with_file_name(library.file_name().unwrap()),
        )
        .unwrap();
    }
}

/// Puts a video of two seconds with sound at `to`.
fn video(to: &str, name: &str) {
    let videos = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/pictures/tests/videos");
    fs::copy(videos.join(name), to).unwrap();
}

fn search(text: &str) -> SearchText {
    SearchText {
        text: text.into(),
        shortcuts: Vec::new(),
    }
}

fn view(path: &str, text: &str) -> PreviewView {
    PreviewView {
        path: path.into(),
        page: None,
        width: 400,
        height: 400,
        search: Some(search(text)),
    }
}

/// A scanned page: lines are drawn on it and it has no text. The note the
/// test plugin takes for its text says "invoice".
fn scan() -> Vec<u8> {
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>",
        "<< /Length 23 >>\nstream\n5 w 10 10 m 190 90 l S  \nendstream",
    ];
    let mut file = "%PDF-1.7\n% invoice 2048\n".to_owned();
    let mut at = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        at.push(file.len());
        file += &format!("{} 0 obj\n{object}\nendobj\n", i + 1);
    }
    let table = file.len();
    file += "xref\n0 5\n0000000000 65535 f \n";
    for at in at {
        file += &format!("{at:010} 00000 n \n");
    }
    file += &format!("trailer << /Size 5 /Root 1 0 R >>\nstartxref\n{table}\n%%EOF");
    file.into_bytes()
}

/// A Photoshop file of 2 by 1 grey points, without layers.
fn psd() -> Vec<u8> {
    let mut bytes = b"8BPS\0\x01\0\0\0\0\0\0\0\x01\0\0\0\x01\0\0\0\x02\0\x08\0\x01".to_vec();
    bytes.extend([0; 14]);
    bytes.extend([50, 200]);
    bytes
}

/// A 2 by 1 BMP, with text behind it that the test plugin reads.
fn picture(text: &str) -> Vec<u8> {
    let mut bytes = b"BM".to_vec();
    for n in [62u32, 0, 54, 40, 2, 1] {
        bytes.extend(n.to_le_bytes());
    }
    bytes.extend([1, 0, 24, 0]);
    bytes.extend([0; 24]);
    bytes.extend([200, 100, 50, 200, 100, 50, 0, 0]);
    bytes.extend(text.as_bytes());
    bytes
}

impl Tray {
    fn found_by(&mut self, path: &str, text: &str) -> FoundBy {
        let id = self.id();
        let (path, search) = (path.to_owned(), search(text));
        let ask = TrayRequest::PreviewText { id, path, search };
        self.link.send(&ask).unwrap();
        match self.answer() {
            ServiceReply::PreviewText { id: got, found } if got == id => found,
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn read_page(&mut self, machine: &str, path: &str, text: &str) -> PageMarks {
        let id = self.id();
        self.link
            .send(&TrayRequest::PreviewPage {
                id,
                machine: machine.into(),
                path: path.into(),
                page: 0,
                search: search(text),
            })
            .unwrap();
        match self.answer() {
            ServiceReply::PreviewMarks { id: got, page } if got == id => page,
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn preview_from(&mut self, machine: &str, view: PreviewView) -> PreviewPicture {
        let id = self.id();
        let machine = machine.to_owned();
        self.link
            .send(&TrayRequest::PreviewFrom { id, machine, view })
            .unwrap();
        match self.answer() {
            ServiceReply::Preview { id: got, preview } if got == id => preview,
            other => panic!("unexpected answer: {other:?}"),
        }
    }

    fn read_text(&mut self, machine: &str, path: &str, part: Option<u32>) -> FileText {
        self.read_text_for(machine, path, part, None)
    }

    fn read_text_for(
        &mut self,
        machine: &str,
        path: &str,
        part: Option<u32>,
        text: Option<&str>,
    ) -> FileText {
        let id = self.id();
        let (machine, path) = (machine.to_owned(), path.to_owned());
        let ask = TrayRequest::ReadText {
            id,
            machine,
            path,
            part,
            search: text.map(search),
        };
        self.link.send(&ask).unwrap();
        match self.answer() {
            ServiceReply::Text { id: got, text } if got == id => text,
            other => panic!("unexpected answer: {other:?}"),
        }
    }
}

#[test]
fn a_scanned_page_is_read_again_for_its_marks() {
    let setup = Setup::new("preview-scan");
    let path = setup.path("scan.pdf");
    fs::write(&path, scan()).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    tray.done(1);

    let found = tray.found_by(&path, "INVOICE");
    assert_eq!((found.parts, found.of), (vec![0], 1));
    assert_eq!(found.terms[0].text, "invoice");
    let page = tray.read_page("", &path, "invoice");
    assert_eq!(page.problem, "");
    assert_eq!(page.marks.len(), 1);
    assert!((page.marks[0].x - 0.1).abs() < 1e-6, "{:?}", page.marks);
    assert!(tray.read_page("", &path, "nothing").marks.is_empty());
    // Only files of the index are opened.
    let outside = setup.key_file.with_extension("pdf");
    fs::write(&outside, scan()).unwrap();
    let page = tray.read_page("", &outside.display().to_string(), "invoice");
    assert!(page.problem.contains("not in the index"), "{page:?}");
    // Locked, nothing is said of the text.
    tray.command(|id| TrayRequest::LockImages { id }).unwrap();
    assert_eq!(tray.found_by(&path, "invoice"), FoundBy::default());
    drop(tray);
    svc.stop();
}

#[test]
fn a_paired_machine_sees_indexed_files_and_their_marks_once_it_gave_the_password() {
    let a = Setup::new("preview-peer-a").named("a");
    let image = a.path("receipt.bmp");
    fs::write(&image, picture("invoice")).unwrap();
    let pdf = a.path("scan.pdf");
    fs::write(&pdf, scan()).unwrap();
    let notes = a.path("notes.ini");
    fs::write(&notes, "re\u{e7}u\r\n2048\r\n").unwrap();
    let large = a.path("large.log");
    let line = "one line of many\n";
    let lines = line.repeat(MAX_WHOLE_TEXT / line.len() + 9);
    fs::write(&large, lines + "the last line\n").unwrap();
    let letter = a.path("letter.rtf");
    fs::write(&letter, r"{\rtf1 invoice}").unwrap();
    let program = a.path("program.exe");
    fs::write(&program, [77, 90, 0, 1]).unwrap();
    let film = a.path("film.mp4");
    video(&film, "film.mp4");
    let stream = a.path("stream.ts");
    video(&stream, "stream.ts");
    let music = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/pictures/tests/music");
    let (with_cover, without) = (a.path("song.mp3"), a.path("song.wav"));
    fs::copy(music.join("tone.mp3"), &with_cover).unwrap();
    fs::copy(music.join("tone.wav"), &without).unwrap();
    let photoshop = a.path("a.psd");
    fs::write(&photoshop, psd()).unwrap();
    let (svc_a, _log_a) = a.start(Rights::AsService);
    add_ffmpeg(&preview::place(&a.dir.join("me")));
    let mut tray_a = Tray::connect(&a.channel);
    tray_a.protect(Protection::Password, PASSWORD, "").unwrap();
    tray_a.on();
    tray_a.done(2);
    let b = Setup::new("preview-peer-b").named("b");
    let (svc_b, _log_b) = b.start(Rights::AsService);
    let mut tray = Tray::connect(&b.channel);
    let (key_a, port_a) = svc_a.peer_node(|n| (n.public_key(), n.port())).unwrap();
    let key_b = svc_b.peer_node(|n| n.public_key()).unwrap();
    svc_a.peer_node(|n| n.add_peer("b", &key_b).unwrap());
    svc_b.peer_node(|n| {
        n.add_peer("a", &key_a).unwrap();
        n.add_seen("a", (std::net::Ipv4Addr::LOCALHOST, port_a).into(), &key_a);
    });

    // Without the password: the picture, and nothing of its text.
    let shown = tray.preview_from("a", view(&image, "invoice"));
    assert_eq!((shown.problem.as_str(), shown.pages), ("", 0));
    assert_eq!(&shown.picture[..2], [0xFF, 0xD8]);
    assert!(shown.marks.is_empty());
    let shown = tray.preview_from("a", view(&pdf, "invoice"));
    assert_eq!((shown.problem.as_str(), shown.pages), ("", 1));
    assert!(shown.scans.is_empty());
    assert_eq!(tray.read_page("a", &pdf, "invoice"), PageMarks::default());
    assert_eq!(tray.read_text("a", &letter, None), FileText::NotText);

    tray.command(|id| TrayRequest::SendTextKey {
        id,
        machine: "a".into(),
        password: Password(PASSWORD.into()),
        key_file: String::new(),
    })
    .unwrap();
    let shown = tray.preview_from("a", view(&image, "invoice"));
    assert_eq!(shown.marks.len(), 1, "{}", shown.problem);
    assert_eq!(tray.preview_from("a", view(&pdf, "invoice")).scans, [0]);
    assert_eq!(tray.read_page("a", &pdf, "invoice").marks.len(), 1);

    // Text files come whole, or in parts when they are large.
    let whole = FileText::Whole("re\u{e7}u\n2048".into());
    assert_eq!(tray.read_text("a", &notes, None), whole);
    let FileText::Part {
        part: 0,
        parts,
        text,
    } = tray.read_text("a", &large, None)
    else {
        panic!("not in parts");
    };
    assert!(parts > 100 && text.starts_with("one line of many\none"));
    let last = tray.read_text("a", &large, Some(parts - 1));
    assert!(matches!(last, FileText::Part { part, .. } if part == parts - 1));
    let after = tray.read_text("a", &large, Some(parts));
    assert!(matches!(after, FileText::Problem(_)), "{after:?}");
    // The first part with the match comes first.
    let found = tray.read_text_for("a", &large, None, Some("last"));
    let FileText::Part { part, parts, text } = found else {
        panic!("not in parts");
    };
    assert!(part > parts - 3 && text.contains("the last line"), "{part}");
    assert_eq!(tray.read_text("a", &program, None), FileText::NotText);
    let drawn = tray.preview_from("a", view(&notes, "x"));
    assert!(drawn.problem.contains("no preview"), "{drawn:?}");

    // A video: its picture, length and size.
    assert_eq!(tray.read_text("a", &stream, None), FileText::NotText);
    for path in [&film, &stream] {
        let shown = tray.preview_from("a", view(path, "x"));
        assert_eq!((shown.problem.as_str(), shown.pages), ("", 0));
        assert_eq!(&shown.picture[..2], [0xFF, 0xD8]);
        let facts = shown.video.unwrap();
        assert_eq!((facts.width, facts.height), (320, 240));
        assert!((1900..=2200).contains(&facts.length), "{facts:?}");
    }

    // Music: what it says, and its cover when it has one.
    for (path, cover) in [(&with_cover, true), (&without, false)] {
        assert_eq!(tray.read_text("a", path, None), FileText::NotText);
        let shown = tray.preview_from("a", view(path, "x"));
        assert_eq!((shown.problem.as_str(), shown.pages), ("", 0));
        assert_eq!(shown.picture.starts_with(&[0xFF, 0xD8]), cover);
        assert!(shown.video.is_none() && cover != shown.picture.is_empty());
        let facts = shown.music.unwrap();
        assert_eq!((facts.artist.as_str(), facts.length), ("Ann_Test", 4000));
    }
    let shown = tray.preview_from("a", view(&photoshop, "x"));
    assert_eq!((shown.problem.as_str(), shown.pages), ("", 0));
    assert_eq!(&shown.picture[..2], [0xFF, 0xD8]);

    // The service's own files are given to nobody.
    let own = a.folders.settings_file().display().to_string();
    let refused = tray.read_text("a", &own, None);
    assert_eq!(
        refused,
        FileText::Problem("This is one of CenterSearch's own files, which are not shown.".into())
    );
    // A file outside the index is not opened.
    let secret = a.key_file.with_extension("png");
    fs::write(&secret, picture("")).unwrap();
    let shown = tray.preview_from("a", view(&secret.display().to_string(), "x"));
    assert!(shown.problem.contains("not in the index"), "{shown:?}");
    assert!(shown.picture.is_empty());
    let shown = tray.preview_from("nobody", view(&image, "x"));
    assert!(shown.problem.contains("not on the network"), "{shown:?}");
    drop((tray, tray_a));
    svc_b.stop();
    svc_a.stop();
}

#[test]
fn a_paired_machine_gets_files_and_no_key_file() {
    let a = Setup::new("preview-account-a").named("a");
    a.image("scan.png", "invoice");
    let (notes, key) = (a.path("notes.txt"), a.path("key.txt"));
    fs::write(&notes, "2048").unwrap();
    fs::write(&key, "the key is this text, thirty-two bytes and more").unwrap();
    let (svc_a, _log_a) = a.start(Rights::AsService);
    let mut tray_a = Tray::connect(&a.channel);
    tray_a.protect(Protection::KeyFile, "", &key).unwrap();
    tray_a.on();
    tray_a.done(1);
    let b = Setup::new("preview-account-b").named("b");
    let (svc_b, _log_b) = b.start(Rights::AsService);
    let mut tray = Tray::connect(&b.channel);
    let (key_a, port_a) = svc_a.peer_node(|n| (n.public_key(), n.port())).unwrap();
    let key_b = svc_b.peer_node(|n| n.public_key()).unwrap();
    svc_a.peer_node(|n| n.add_peer("b", &key_b).unwrap());
    svc_b.peer_node(|n| {
        n.add_peer("a", &key_a).unwrap();
        n.add_seen("a", (std::net::Ipv4Addr::LOCALHOST, port_a).into(), &key_a);
    });

    assert_eq!(
        tray.read_text("a", &notes, None),
        FileText::Whole("2048".into())
    );
    assert_eq!(
        tray.read_text("a", &key, None),
        FileText::Problem("This is one of CenterSearch's own files, which are not shown.".into())
    );
    drop((tray, tray_a));
    svc_b.stop();
    svc_a.stop();
}

#[test]
fn a_newer_preview_ends_the_one_before_and_only_it_is_answered() {
    let setup = Setup::new("preview-newer");
    let path = setup.path("scan.pdf");
    fs::write(&path, scan()).unwrap();
    let (svc, _log) = setup.start(Rights::AsService);
    let mut tray = Tray::connect(&setup.channel);
    tray.protect(Protection::Password, PASSWORD, "").unwrap();
    tray.on();
    tray.done(1);
    for _ in 0..5 {
        let id = tray.id();
        tray.link
            .send(&TrayRequest::PreviewPage {
                id,
                machine: String::new(),
                path: path.clone(),
                page: 0,
                search: search("invoice"),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(15));
    }
    // Its answer is the only one: `read_page` takes no other.
    assert_eq!(tray.read_page("", &path, "invoice").marks.len(), 1);
    drop(tray);
    svc.stop();
}
