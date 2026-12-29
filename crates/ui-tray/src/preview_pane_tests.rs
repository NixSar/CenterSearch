use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;

use core_protocol::message::{MarkTerm, MatchLine, RowOpen, Timestamp};

use super::*;

/// What was asked of the programs, and what each still has to tell.
#[derive(Default)]
struct Fake {
    started: usize,
    ended: usize,
    asked: Vec<Ask>,
    tells: VecDeque<(Told, Vec<u8>)>,
}

struct FakeProgram(Rc<RefCell<Fake>>);

impl Draws for FakeProgram {
    fn ask(&self, ask: Ask, _bytes: Vec<u8>) {
        self.0.borrow_mut().asked.push(ask);
    }

    fn told(&self) -> Option<(Told, Vec<u8>)> {
        self.0.borrow_mut().tells.pop_front()
    }
}

impl Drop for FakeProgram {
    fn drop(&mut self) {
        self.0.borrow_mut().ended += 1;
    }
}

struct Test {
    pane: Pane,
    fake: Rc<RefCell<Fake>>,
    subject: Option<Subject>,
    room: (u32, u32),
    now: Instant,
}

impl Test {
    fn new(subject: Subject) -> Self {
        let fake = Rc::new(RefCell::new(Fake::default()));
        let made = Rc::clone(&fake);
        let start: Start = Box::new(move || {
            made.borrow_mut().started += 1;
            Box::new(FakeProgram(Rc::clone(&made)))
        });
        Self {
            pane: Pane::new(start, crate::sound::speakers(), 0.5),
            fake,
            subject: Some(subject),
            room: (300, 400),
            now: Instant::now(),
        }
    }

    /// The next frame, this much later.
    fn frame(&mut self, ms: u64) {
        self.now += Duration::from_millis(ms);
        self.pane.update(self.subject.clone(), self.room, self.now);
    }

    fn tell(&mut self, told: Told) {
        let bytes = match &told {
            Told::Picture { width, height, .. } => vec![0; (width * height * 3) as usize],
            _ => Vec::new(),
        };
        self.fake.borrow_mut().tells.push_back((told, bytes));
        self.frame(1);
    }

    fn drawn(&mut self, page: u32) {
        self.tell(Told::Picture {
            page,
            width: 3,
            height: 4,
            marks: Vec::new(),
        });
    }

    fn asked(&self) -> Vec<Ask> {
        std::mem::take(&mut self.fake.borrow_mut().asked)
    }

    fn sent(&mut self) -> Vec<TrayRequest> {
        self.pane.take_outbox()
    }
}

fn subject(name: &str, by_text: bool, machine: Option<&str>) -> Subject {
    let row = ResultRow {
        name: name.into(),
        folder: "/photos".into(),
        size: 10,
        modified: Timestamp(1),
        created: Timestamp(1),
        is_dir: false,
        hidden: false,
        system: false,
        cut: false,
        offline: false,
        open: RowOpen::Own,
        line: by_text.then(|| MatchLine {
            text: "invoice".into(),
            bold: vec![(0, 7)],
        }),
    };
    Subject {
        row,
        machine: machine.map(str::to_owned),
        search: SearchText {
            text: "invoice".into(),
            shortcuts: Vec::new(),
        },
    }
}

fn show(page: Page) -> Ask {
    Ask::Show {
        page,
        width: 300,
        height: 400,
        as_jpeg: false,
    }
}

fn mark(x: f32) -> Mark {
    Mark {
        x,
        y: 0.1,
        width: 0.1,
        height: 0.1,
    }
}

fn found(marks: Vec<Mark>, parts: Vec<u32>) -> FoundBy {
    FoundBy {
        terms: vec![MarkTerm {
            text: "invoice".into(),
            case: false,
            accents: false,
        }],
        marks,
        of: parts.len() as u32,
        parts,
    }
}

#[test]
fn a_file_found_by_name_is_drawn_at_once_and_the_service_is_not_asked() {
    let mut t = Test::new(subject("a.JPG", false, None));
    t.frame(0);
    let asked = t.asked();
    assert!(
        matches!(&asked[0], Ask::Open { source: Source::Path(p), ending }
        if p == "/photos/a.JPG" && ending == "jpg")
    );
    assert_eq!(asked[1..], [show(Page::FirstMatch)]);
    assert!(t.pane.loading());
    t.tell(Told::Opened { pages: 0 });
    t.drawn(0);
    assert!(!t.pane.loading() && t.pane.picture().is_some());
    assert_eq!(t.pane.pages(), None);
    assert!(t.sent().is_empty());
}

#[test]
fn another_file_in_focus_ends_the_program_and_what_the_service_does() {
    let mut t = Test::new(subject("a.jpg", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("the text is not asked for");
    };
    t.subject = Some(subject("b.pdf", false, None));
    t.frame(5);
    assert_eq!(t.sent(), [TrayRequest::StopPreview { id }]);
    {
        let fake = t.fake.borrow();
        assert_eq!((fake.started, fake.ended), (2, 1));
    }
    // The former file's answer comes late: it is not this one's.
    let late = ServiceReply::PreviewText {
        id,
        found: found(vec![mark(0.5)], Vec::new()),
    };
    assert!(t.pane.on_reply(&late));
    assert!(t.pane.marks().is_empty());
    t.subject = None;
    t.frame(5);
    assert_eq!(t.fake.borrow().ended, 2);
}

#[test]
fn folders_and_files_out_of_reach_start_nothing() {
    let mut folder = subject("a.jpg", false, None);
    folder.row.is_dir = true;
    let mut offline = subject("a.jpg", false, None);
    offline.row.offline = true;
    let mut cut = subject("a.jpg", false, None);
    cut.row.cut = true;
    for s in [folder, offline, cut] {
        let mut t = Test::new(s);
        t.frame(0);
        t.frame(1000);
        assert_eq!(t.fake.borrow().started, 0);
        assert!(!t.pane.loading() && t.sent().is_empty());
    }
}

#[test]
fn an_images_matching_lines_are_marked() {
    let mut t = Test::new(subject("a.png", true, None));
    t.frame(0);
    assert_eq!(t.asked().len(), 1, "it waits for the text");
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("the text is not asked for");
    };
    let reply = ServiceReply::PreviewText {
        id,
        found: found(vec![mark(0.5)], Vec::new()),
    };
    t.pane.on_reply(&reply);
    t.frame(1);
    assert_eq!(t.asked().last(), Some(&show(Page::FirstMatch)));
    t.tell(Told::Opened { pages: 0 });
    t.drawn(0);
    assert_eq!(t.pane.marks(), [mark(0.5)]);
}

#[test]
fn without_an_answer_about_the_text_the_file_is_drawn_after_a_moment() {
    let mut t = Test::new(subject("a.png", true, None));
    t.frame(0);
    t.asked();
    t.frame(400);
    assert!(t.asked().is_empty());
    t.frame(200);
    assert_eq!(t.asked(), [show(Page::FirstMatch)]);
}

#[test]
fn a_scanned_page_without_the_match_leads_to_the_next_one() {
    let mut t = Test::new(subject("a.pdf", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("the text is not asked for");
    };
    let reply = ServiceReply::PreviewText {
        id,
        found: found(Vec::new(), vec![2]),
    };
    t.pane.on_reply(&reply);
    t.frame(1);
    t.tell(Told::Opened { pages: 9 });
    t.tell(Told::Found {
        found: vec![],
        scans: vec![2, 5],
        done: false,
    });
    t.drawn(2);
    let TrayRequest::PreviewPage { id, page: 2, .. } = t.sent()[0] else {
        panic!("page 2 is not read again");
    };
    assert!(t.pane.loading());
    t.asked();
    let nothing = ServiceReply::PreviewMarks {
        id,
        page: PageMarks::default(),
    };
    t.pane.on_reply(&nothing);
    assert_eq!(t.asked(), [show(Page::Number(5))]);
    t.drawn(5);
    let TrayRequest::PreviewPage { id, page: 5, .. } = t.sent()[0] else {
        panic!("page 5 is not read again");
    };
    let marks = ServiceReply::PreviewMarks {
        id,
        page: PageMarks {
            problem: String::new(),
            marks: vec![mark(0.2)],
        },
    };
    t.pane.on_reply(&marks);
    assert_eq!(t.pane.pages(), Some((5, 9)));
    assert_eq!(t.pane.marks(), [mark(0.2)]);
    assert!(!t.pane.loading());
    assert!(!t.pane.has_match(false), "page 2 has none");
}

#[test]
fn the_buttons_go_between_matches_and_pages() {
    let mut t = Test::new(subject("a.pdf", false, None));
    t.frame(0);
    t.tell(Told::Opened { pages: 9 });
    t.tell(Told::Found {
        found: vec![1, 4],
        scans: vec![],
        done: true,
    });
    t.drawn(1);
    t.asked();
    assert!(t.pane.has_matches() && t.pane.has_match(true) && !t.pane.has_match(false));
    t.pane.go_to_match(true);
    assert_eq!(t.asked(), [show(Page::Number(4))]);
    t.drawn(4);
    assert!(t.pane.has_match(false) && !t.pane.has_match(true));
    t.pane.go_to_page(5);
    assert_eq!(t.asked(), [show(Page::Number(5))]);
    t.pane.go_to_page(9);
    assert!(t.asked().is_empty(), "there is no tenth page");
}

#[test]
fn only_the_page_asked_for_last_is_shown_and_its_marks_only_on_it() {
    let mut t = Test::new(subject("a.pdf", false, None));
    t.frame(0);
    t.tell(Told::Opened { pages: 9 });
    let marked = |page| Told::Picture {
        page,
        width: 3,
        height: 4,
        marks: vec![mark(page as f32 / 10.0)],
    };
    t.tell(marked(0));
    t.pane.go_to_page(1);
    t.pane.go_to_page(2);
    assert!(t.pane.marks().is_empty(), "page 1 is still on screen");
    t.tell(marked(1));
    assert_eq!(t.pane.pages(), Some((2, 9)));
    assert!(t.pane.loading() && t.pane.marks().is_empty());
    t.tell(marked(2));
    assert!(!t.pane.loading());
    assert_eq!(t.pane.marks(), [mark(0.2)]);
}

#[test]
fn a_late_answer_about_the_text_does_not_leave_the_page_gone_to() {
    let mut t = Test::new(subject("a.pdf", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("the text is not asked for");
    };
    t.frame(600);
    t.tell(Told::Opened { pages: 9 });
    t.drawn(0);
    t.pane.go_to_page(4);
    t.asked();
    let reply = ServiceReply::PreviewText {
        id,
        found: found(Vec::new(), vec![2]),
    };
    t.pane.on_reply(&reply);
    assert!(matches!(t.asked()[..], [Ask::Find { .. }]));
    t.drawn(4);
    assert_eq!(t.pane.pages(), Some((4, 9)));
}

#[test]
fn after_a_page_that_cannot_be_drawn_the_others_still_are() {
    let mut t = Test::new(subject("a.pdf", false, None));
    t.frame(0);
    t.tell(Told::Opened { pages: 9 });
    t.drawn(0);
    t.pane.go_to_page(1);
    t.tell(Told::Failed("The page could not be drawn.".into()));
    assert!(t.pane.problem().is_some());
    assert_eq!(t.pane.pages(), Some((1, 9)));
    t.asked();
    t.pane.go_to_page(2);
    assert!(t.pane.problem().is_none() && t.pane.loading());
    let asked = t.asked();
    assert!(matches!(asked[0], Ask::Open { .. }));
    assert_eq!(asked[1..], [show(Page::Number(2))]);
    t.tell(Told::Opened { pages: 9 });
    t.drawn(2);
    assert!(t.pane.picture().is_some() && !t.pane.loading());
}

/// A paired computer's scanned PDF, its page 2 sent and not drawn yet.
fn scanned_there() -> Test {
    let mut t = Test::new(subject("a.pdf", true, Some("nas")));
    t.frame(0);
    t.frame(200);
    let TrayRequest::PreviewFrom { id, .. } = t.sent()[0] else {
        panic!("nothing is asked for");
    };
    let preview = PreviewPicture {
        pages: 9,
        page: 2,
        picture: vec![1],
        scans: vec![2, 5],
        ..PreviewPicture::default()
    };
    t.pane.on_reply(&ServiceReply::Preview { id, preview });
    t
}

#[test]
fn a_page_on_its_way_from_a_paired_computer_is_not_ended_by_the_one_before() {
    let mut t = scanned_there();
    t.pane.go_to_match(true);
    // Nothing is on screen yet, so the first match after page 0 is asked.
    assert!(matches!(t.sent()[..], [TrayRequest::PreviewFrom { .. }]));
    t.drawn(0);
    assert!(t.sent().is_empty(), "page 2 is not read again now");
}

#[test]
fn a_paired_computers_page_that_fails_does_not_stop_the_others() {
    let mut t = scanned_there();
    t.drawn(0);
    t.sent();
    t.pane.go_to_page(3);
    let [.., TrayRequest::PreviewFrom { id, .. }] = t.sent()[..] else {
        panic!("page 3 is not asked for");
    };
    let preview = PreviewPicture {
        problem: "The page could not be drawn.".into(),
        ..PreviewPicture::default()
    };
    t.pane.on_reply(&ServiceReply::Preview { id, preview });
    assert_eq!(t.pane.pages(), Some((3, 9)));
    assert!(t.pane.problem().is_some());
    t.pane.go_to_page(4);
    assert!(t.pane.problem().is_none() && t.pane.loading());
}

#[test]
fn another_size_is_drawn_once_it_stays() {
    let mut t = Test::new(subject("a.pdf", false, None));
    t.frame(0);
    t.tell(Told::Opened { pages: 2 });
    t.drawn(1);
    t.asked();
    t.room = (500, 400);
    t.frame(10);
    t.room = (600, 400);
    t.frame(100);
    t.frame(50);
    assert!(t.asked().is_empty());
    t.frame(100);
    let asked = t.asked();
    assert!(matches!(
        asked[..],
        [Ask::Show {
            page: Page::Number(1),
            width: 600,
            ..
        }]
    ));
}

#[test]
fn a_paired_computers_file_is_asked_for_once_the_focus_stays() {
    let mut t = Test::new(subject("a.pdf", true, Some("nas")));
    t.frame(0);
    t.subject = Some(subject("b.pdf", true, Some("nas")));
    t.frame(50);
    assert!(t.sent().is_empty(), "passed over");
    t.frame(110);
    let sent = t.sent();
    let [TrayRequest::PreviewFrom { id, machine, view }] = &sent[..] else {
        panic!("{sent:?}");
    };
    assert_eq!(
        (machine.as_str(), view.path.as_str()),
        ("nas", "/photos/b.pdf")
    );
    assert!(view.page.is_none() && view.search.is_some());
    assert_eq!(t.fake.borrow().started, 0);
    let reply = ServiceReply::Preview {
        id: *id,
        preview: PreviewPicture {
            pages: 6,
            page: 3,
            picture: vec![1],
            marks: vec![mark(0.3)],
            found: vec![3, 4],
            ..PreviewPicture::default()
        },
    };
    t.pane.on_reply(&reply);
    let asked = t.asked();
    assert!(matches!(
        &asked[0],
        Ask::Open {
            source: Source::Bytes,
            ..
        }
    ));
    t.tell(Told::Opened { pages: 0 });
    t.drawn(0);
    assert_eq!(t.pane.pages(), Some((3, 6)));
    assert_eq!(t.pane.marks(), [mark(0.3)]);
    t.pane.go_to_match(true);
    assert!(matches!(&t.sent()[..],
        [TrayRequest::PreviewFrom { view, .. }] if view.page == Some(4)));
}

#[test]
fn a_reason_is_shown_and_a_lost_connection_is_one() {
    let mut t = Test::new(subject("a.png", false, None));
    t.frame(0);
    t.tell(Told::Failed("The image is damaged.".into()));
    assert_eq!(t.pane.problem(), Some("The image is damaged."));
    assert!(!t.pane.loading());
    t.subject = Some(subject("a.png", false, Some("nas")));
    t.frame(1);
    t.frame(200);
    assert_eq!(t.sent().len(), 1);
    assert_eq!(t.pane.waits_for(), None);
    t.pane.disconnected();
    assert_eq!(t.pane.problem(), Some(NO_CONNECTION));

    // The computer is there again: it is asked once more.
    t.frame(200);
    assert!(t.sent().is_empty());
    assert_eq!(t.pane.waits_for(), Some(Some("nas")));
    t.pane.ask_again();
    t.frame(1);
    t.frame(200);
    assert_eq!(t.pane.problem(), None);
    assert!(matches!(&t.sent()[..], [TrayRequest::PreviewFrom { .. }]));
    assert_eq!(t.pane.waits_for(), None);
}

fn text(parts: u32, markdown: bool) -> Told {
    Told::Text { parts, markdown }
}

#[test]
fn a_file_of_any_other_ending_is_opened_and_shown_when_it_is_text() {
    for (name, ending) in [("a.TXT", "txt"), ("Makefile", ""), (".gitignore", "")] {
        let mut t = Test::new(subject(name, false, None));
        t.frame(0);
        let open = Ask::Open {
            source: Source::Path(full_path(&t.subject.as_ref().unwrap().row)),
            ending: ending.into(),
        };
        assert_eq!(t.asked(), [open]);
        assert!(t.pane.loading() && t.sent().is_empty());
        t.tell(text(9, false));
        assert!(!t.pane.loading());
        t.pane.need_parts(4, 4);
        let part = |part| Ask::Text { part };
        assert_eq!(t.asked(), [part(4), part(5), part(3)]);
        t.pane.need_parts(4, 4);
        assert!(t.asked().is_empty(), "each is asked for once");
        t.tell(Told::TextPart { part: 4 });
        assert!(t.pane.text().unwrap().part(4).is_some());
        // Far from it, the part is forgotten.
        t.pane.need_parts(8, 20);
        assert!(t.pane.text().unwrap().part(4).is_none());
        assert_eq!(t.asked(), [part(8), part(7)]);
    }
}

#[test]
fn contents_that_are_not_text_leave_only_the_files_details() {
    let mut t = Test::new(subject("a.exe", false, None));
    t.frame(0);
    t.tell(Told::NotText);
    assert!(!t.pane.loading() && t.pane.text().is_none() && t.pane.problem().is_none());
    // Nothing more is wanted of the program, nor heard from it.
    assert_eq!(t.fake.borrow().ended, 1);
    t.tell(Told::Failed("The program ended.".into()));
    assert_eq!(t.pane.problem(), None);
}

#[test]
fn a_markdown_file_is_asked_for_as_blocks_once() {
    let mut t = Test::new(subject("a.md", false, None));
    t.frame(0);
    t.tell(text(1, true));
    t.asked();
    t.pane.need_document();
    t.pane.need_document();
    assert_eq!(t.asked(), [Ask::Markdown]);
    let document = Document {
        links: vec!["https://example.org".into()],
        ..Document::default()
    };
    let told = (Told::Markdown, preview::pack(&document));
    t.fake.borrow_mut().tells.push_back(told);
    t.frame(1);
    assert_eq!(t.pane.text().unwrap().document(), Some(&document));
}

/// What the service was asked for about a paired computer's text.
fn text_asked(t: &mut Test) -> (RequestId, Option<u32>) {
    match t.sent().pop() {
        Some(TrayRequest::ReadText {
            id, machine, part, ..
        }) if machine == "nas" => (id, part),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_paired_computers_text_is_read_there_and_shown_here() {
    let mut t = Test::new(subject("a.md", false, Some("nas")));
    t.frame(0);
    assert!(t.sent().is_empty());
    t.frame(100);
    let (id, part) = text_asked(&mut t);
    assert_eq!((part, t.fake.borrow().started), (None, 0));
    let text = FileText::Whole("# a".into());
    t.pane.on_reply(&ServiceReply::Text { id, text });
    let open = Ask::Open {
        source: Source::Bytes,
        ending: "md".into(),
    };
    assert_eq!(t.asked(), [open]);
    t.frame(1000);
    assert!(t.sent().is_empty(), "it is asked for once");
}

#[test]
fn a_paired_computers_large_text_comes_in_parts_one_at_a_time() {
    let mut t = Test::new(subject("a.log", false, Some("nas")));
    t.frame(0);
    t.frame(100);
    let (id, _) = text_asked(&mut t);
    let part = |part: u32| FileText::Part {
        part,
        parts: 500,
        text: format!("{part}"),
    };
    t.pane.on_reply(&ServiceReply::Text { id, text: part(0) });
    assert_eq!(t.pane.text().unwrap().part(0), Some("0"));
    t.pane.need_parts(7, 8);
    t.pane.need_parts(7, 8);
    let (id, asked) = text_asked(&mut t);
    assert_eq!(asked, Some(7));
    assert!(t.sent().is_empty());
    t.pane.on_reply(&ServiceReply::Text { id, text: part(7) });
    t.pane.need_parts(7, 8);
    assert_eq!(text_asked(&mut t).1, Some(8));
    // Another file: the part on its way is no longer wanted.
    t.subject = Some(subject("b.log", false, None));
    t.frame(1);
    assert!(matches!(t.sent()[..], [TrayRequest::StopPreview { .. }]));
    let id = 99;
    let text = FileText::Problem("no".into());
    t.pane.on_reply(&ServiceReply::Text { id, text });
    assert!(t.pane.problem().is_none());
}

#[test]
fn a_text_file_that_changed_keeps_its_place_and_is_read_again() {
    let mut t = Test::new(subject("a.log", false, None));
    t.frame(0);
    t.tell(text(9, false));
    t.pane.need_parts(4, 4);
    t.tell(Told::TextPart { part: 4 });
    let number = t.pane.text().unwrap().number;
    t.asked();
    // Another search that finds it changes nothing.
    t.subject.as_mut().unwrap().search.text = "other".into();
    t.frame(1);
    assert_eq!(t.fake.borrow().started, 1);
    t.subject.as_mut().unwrap().row.size += 1;
    t.frame(1);
    assert_eq!((t.fake.borrow().started, t.fake.borrow().ended), (2, 1));
    let shown = t.pane.text().unwrap();
    assert!(shown.number == number && shown.part(4).is_some());
    t.tell(text(10, false));
    t.asked();
    t.pane.need_parts(4, 4);
    assert_eq!(t.asked()[0], Ask::Text { part: 4 });
    t.tell(Told::TextPart { part: 4 });
    t.pane.need_parts(4, 4);
    assert!(!t.asked().contains(&Ask::Text { part: 4 }));
    assert_eq!(t.pane.text().unwrap().parts, 10);
    assert_eq!(t.pane.text().unwrap().number, number);
}

#[test]
fn a_part_that_is_not_the_one_asked_for_ends_the_waiting() {
    for answer in [
        FileText::NotText,
        FileText::Part {
            part: 6,
            parts: 500,
            text: "x".into(),
        },
    ] {
        let mut t = Test::new(subject("a.log", false, Some("nas")));
        t.frame(0);
        t.frame(100);
        let (id, _) = text_asked(&mut t);
        let text = FileText::Part {
            part: 0,
            parts: 500,
            text: "x".into(),
        };
        t.pane.on_reply(&ServiceReply::Text { id, text });
        t.pane.need_parts(7, 7);
        let (id, _) = text_asked(&mut t);
        t.pane.on_reply(&ServiceReply::Text { id, text: answer });
        assert_eq!(t.pane.problem(), Some(CHANGED));
    }
}

#[test]
fn more_than_a_part_can_hold_is_not_taken() {
    let mut t = Test::new(subject("a.log", false, None));
    t.frame(0);
    t.tell(text(2, false));
    let told = (Told::TextPart { part: 0 }, vec![b'\n'; MAX_TEXT_PART + 1]);
    t.fake.borrow_mut().tells.push_back(told);
    t.frame(1);
    assert_eq!(t.pane.problem(), Some(preview::STOPPED));
}

const FILM: VideoFacts = VideoFacts {
    length: 60_000,
    width: 1920,
    height: 1080,
};

fn is_a_video(sound: bool) -> Told {
    Told::Video { facts: FILM, sound }
}

fn frame(run: u32, at: u64) -> (Told, Vec<u8>) {
    let (width, height) = (1, 1);
    let told = Told::Frame {
        run,
        at,
        width,
        height,
    };
    (told, vec![9; 3])
}

#[test]
fn a_video_shows_its_picture_and_facts_and_is_played_and_paused() {
    let mut t = Test::new(subject("a.mp4", false, None));
    t.frame(0);
    t.tell(is_a_video(false));
    assert!(t.pane.video() == Some(FILM) && t.pane.can_play() && t.pane.loading());
    t.drawn(0);
    assert!(!t.pane.loading() && !t.pane.playing());
    assert!(t.pane.pages().is_none(), "it has no pages");
    t.asked();

    t.pane.play(true, t.now);
    let (width, height) = t.room;
    let go = |run, at| Ask::Go {
        run,
        at,
        width,
        height,
    };
    assert_eq!(t.asked(), [go(1, 0)]);
    t.fake.borrow_mut().tells.push_back(frame(1, 0));
    t.tell(Told::Ready { run: 1, until: 0 });
    assert_eq!(t.pane.picture().unwrap().pixels, [9; 3]);
    assert!(matches!(t.asked()[..], [Ask::More { run: 1, now: 0, .. }]));
    t.pane.play(false, t.now);
    assert!(!t.pane.playing());

    // The bar, while it is paused.
    t.pane.go_to_time(30_000, t.now);
    assert_eq!(t.asked(), [go(2, 30_000)]);
    t.tell(Told::Ready {
        run: 2,
        until: 30_000,
    });
    assert_eq!(t.pane.played_at(t.now), Some(30_000));
    assert!(t.asked().is_empty(), "nothing is made while it is paused");

    // Another size while it is paused: the same place is drawn again.
    t.room = (300, 200);
    t.frame(1);
    t.frame(1000);
    let asked = t.asked();
    assert!(
        matches!(
            asked[..],
            [Ask::Go {
                run: 3,
                at: 30_000,
                width: 300,
                height: 200
            }]
        ),
        "{asked:?}"
    );

    // Another file in focus ends it at once.
    t.pane.play(true, t.now);
    t.subject = Some(subject("b.exe", false, None));
    t.frame(1);
    assert!(t.fake.borrow().ended == 1 && !t.pane.playing() && t.pane.video().is_none());
}

#[test]
fn a_ts_file_is_a_video_or_a_text_as_its_contents_tell() {
    let mut t = Test::new(subject("a.ts", false, None));
    t.frame(0);
    t.asked();
    t.tell(is_a_video(true));
    t.frame(1);
    assert!(matches!(t.asked()[..], [Ask::Show { .. }]));
    let mut t = Test::new(subject("a.ts", false, None));
    t.frame(0);
    t.tell(text(1, false));
    assert!(t.pane.text().is_some() && t.pane.video().is_none());
}

#[test]
fn a_paired_computers_video_shows_its_picture_and_is_not_played() {
    for name in ["a.mp4", "a.ts"] {
        let mut t = Test::new(subject(name, false, Some("PC2")));
        t.frame(0);
        t.frame(200);
        let mut sent = t.sent();
        if let [TrayRequest::ReadText { id, .. }] = sent[..] {
            assert_eq!(name, "a.ts");
            let text = FileText::NotText;
            t.pane.on_reply(&ServiceReply::Text { id, text });
            t.frame(1);
            sent = t.sent();
        }
        let [TrayRequest::PreviewFrom { id, .. }] = sent[..] else {
            panic!("{name}: {sent:?}");
        };
        let preview = PreviewPicture {
            picture: vec![1],
            video: Some(FILM),
            ..PreviewPicture::default()
        };
        t.pane.on_reply(&ServiceReply::Preview { id, preview });
        t.tell(Told::Opened { pages: 0 });
        t.drawn(0);
        assert!(t.pane.video() == Some(FILM) && !t.pane.can_play());
        t.pane.play(true, t.now);
        assert!(!t.pane.playing());
    }
}

fn song(cover: bool) -> Told {
    let facts = MusicFacts {
        length: 60_000,
        title: "A".into(),
        format: "MP3, 320 kb/s".into(),
        ..MusicFacts::default()
    };
    Told::Music { facts, cover }
}

#[test]
fn music_is_played_without_a_picture_and_its_cover_is_drawn_again_for_another_size() {
    for cover in [false, true] {
        let mut t = Test::new(subject("a.mp3", false, None));
        t.frame(0);
        assert_eq!(t.asked().len(), 2, "it is opened and asked for its cover");
        t.tell(song(cover));
        assert_eq!(t.pane.loading(), cover);
        assert_eq!(t.pane.no_cover(), !cover);
        if cover {
            t.drawn(0);
        }
        assert!(!t.pane.loading() && t.pane.can_play() && !t.pane.playing());
        assert!(t.pane.has_sound() && t.pane.length() == 60_000);
        assert!(t.pane.video().is_none() && t.pane.pages().is_none());
        t.asked();
        t.pane.play(true, t.now);
        assert!(matches!(t.asked()[..], [Ask::Go { run: 1, at: 0, .. }]));
        t.tell(Told::Ready { run: 1, until: 0 });
        assert!(matches!(t.asked()[..], [Ask::More { run: 1, now: 0, .. }]));
        assert!(t.pane.playing() && !t.pane.loading());

        // Another size does not touch what is heard.
        t.room = (300, 200);
        for _ in 0..4 {
            t.frame(50);
        }
        let asked = t.asked();
        let drawn = asked.iter().filter(|a| matches!(a, Ask::Show { .. }));
        assert_eq!(drawn.count(), usize::from(cover), "{asked:?}");
        assert!(!asked.iter().any(|a| matches!(a, Ask::Go { .. })));
        assert!(t.pane.playing());

        // Another file in focus ends it at once.
        t.subject = Some(subject("b.exe", false, None));
        t.frame(1);
        assert!(t.fake.borrow().ended == 1 && t.pane.music().is_none());
    }
}

#[test]
fn a_paired_computers_music_shows_what_it_says_and_is_not_played() {
    for cover in [false, true] {
        let mut t = Test::new(subject("a.mp3", false, Some("PC2")));
        t.frame(0);
        t.frame(200);
        let [TrayRequest::PreviewFrom { id, .. }] = t.sent()[..] else {
            panic!("not asked for");
        };
        let Told::Music { facts, .. } = song(cover) else {
            unreachable!()
        };
        let preview = PreviewPicture {
            picture: vec![1; usize::from(cover)],
            music: Some(Box::new(facts.clone())),
            ..PreviewPicture::default()
        };
        t.pane.on_reply(&ServiceReply::Preview { id, preview });
        if cover {
            t.tell(Told::Opened { pages: 0 });
            t.drawn(0);
        }
        assert!(!t.pane.loading() && t.pane.no_cover() != cover);
        assert!(t.pane.music() == Some(&facts) && !t.pane.can_play());
        t.pane.play(true, t.now);
        assert!(!t.pane.playing());
    }
}

#[test]
fn a_photoshop_file_and_every_kind_of_music_is_drawn_and_notes_are_not() {
    use core_protocol::sounds::MUSIC_EXTENSIONS;
    for ending in MUSIC_EXTENSIONS.into_iter().chain(["psd"]) {
        assert!(subject(&format!("a.{ending}"), false, None).is_drawn());
    }
    assert!(!subject("a.mid", false, None).is_drawn());
}

fn text_reply(id: RequestId, terms: bool) -> ServiceReply {
    let found = if terms {
        found(Vec::new(), Vec::new())
    } else {
        FoundBy::default()
    };
    ServiceReply::PreviewText { id, found }
}

fn told_found(part: Option<u32>) -> Told {
    Told::Found {
        found: part.into_iter().collect(),
        scans: Vec::new(),
        done: true,
    }
}

#[test]
fn a_text_files_first_match_is_looked_for_and_every_match_marked() {
    let mut t = Test::new(subject("a.log", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("not asked");
    };
    t.tell(text(9, false));
    assert_eq!(t.pane.first_match(false).1, FirstMatch::Awaited);
    t.asked();
    t.pane.on_reply(&text_reply(id, true));
    assert!(matches!(&t.asked()[..], [Ask::Find { terms, .. }] if terms.len() == 1));
    assert_eq!(t.pane.first_match(false).1, FirstMatch::Awaited);
    t.tell(told_found(Some(4)));
    let (look, first) = t.pane.first_match(false);
    assert_eq!(first, FirstMatch::In(4));
    let part = (Told::TextPart { part: 4 }, b"an Invoice, invoice".to_vec());
    t.fake.borrow_mut().tells.push_back(part);
    t.frame(1);
    assert_eq!(t.pane.text().unwrap().marks(4), [(3, 10), (12, 19)]);

    // Changed, it stays where it is; for another search it goes on.
    t.subject.as_mut().unwrap().row.size += 1;
    t.frame(1);
    assert_eq!(t.pane.first_match(false).0, look);
    let subject = t.subject.as_mut().unwrap();
    (subject.row.size, subject.search.text) = (90, "other".into());
    t.frame(1);
    assert_ne!(t.pane.first_match(false).0, look);
    // Also when the same line is found by it.
    let look = t.pane.first_match(false).0;
    t.subject.as_mut().unwrap().search.text = "third".into();
    t.frame(1);
    assert_ne!(t.pane.first_match(false).0, look);
    // Found by its name now: nothing is marked.
    t.subject.as_mut().unwrap().row.line = None;
    t.frame(1);
    t.tell(text(9, false));
    assert_eq!(t.pane.first_match(false).1, FirstMatch::Nowhere);
    assert!(t.pane.text().unwrap().marks(4).is_empty());
}

#[test]
fn a_formatted_text_is_marked_in_its_blocks() {
    use preview::markdown::{Block, Kind, Span};
    let mut t = Test::new(subject("a.md", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("not asked");
    };
    let mut reply = found(Vec::new(), Vec::new());
    reply.terms[0].text = "annual report".into();
    let reply = ServiceReply::PreviewText { id, found: reply };
    t.pane.on_reply(&reply);
    t.tell(text(1, true));
    t.tell(told_found(None));
    t.pane.need_document();
    let span = |text: &str| Span {
        text: text.into(),
        ..Span::default()
    };
    let row = Kind::Row {
        head: false,
        columns: 2,
        cells: vec![vec![span("x")], vec![span("the ann"), span("ual report")]],
    };
    let blocks = vec![
        Block {
            spans: vec![span("a report")],
            ..Block::default()
        },
        Block {
            kind: row,
            ..Block::default()
        },
    ];
    let document = Document {
        blocks,
        links: Vec::new(),
    };
    let bytes = preview::pack(&document);
    t.fake.borrow_mut().tells.push_back((Told::Markdown, bytes));
    t.frame(1);
    assert_eq!(t.pane.first_match(true).1, FirstMatch::In(1));
    let text = t.pane.text().unwrap();
    assert_eq!(text.text_marked(1), Some(1));
    assert_eq!(text.block_marks(1, 1), [(4, 17)]);
    assert!(text.block_marks(0, 0).is_empty());
}

/// What the service was asked for about a document of this computer.
fn stored_asked(t: &mut Test) -> (RequestId, Option<SearchText>) {
    match t.sent().pop() {
        Some(TrayRequest::ReadText {
            id,
            machine,
            part: None,
            search,
            ..
        }) if machine.is_empty() => (id, search),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_document_is_shown_as_its_stored_text_and_gone_to_its_match() {
    let mut t = Test::new(subject("a.DOCX", true, None));
    t.frame(0);
    assert_eq!(t.fake.borrow().started, 0, "its bytes are not opened");
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("not asked");
    };
    t.pane.on_reply(&text_reply(id, true));
    t.frame(1);
    let (id, search) = stored_asked(&mut t);
    assert_eq!(search.unwrap().text, "invoice");
    let text = FileText::Whole("an invoice".into());
    t.pane.on_reply(&ServiceReply::Text { id, text });
    let asked = t.asked();
    let as_text = Ask::Open {
        source: Source::Bytes,
        ending: String::new(),
    };
    assert_eq!(asked[0], as_text);
    assert!(matches!(asked[1], Ask::Find { .. }));

    // A large one comes in parts, the one with the match first.
    let mut t = Test::new(subject("a.epub", true, None));
    t.frame(0);
    let TrayRequest::PreviewText { id, .. } = t.sent()[0] else {
        panic!("not asked");
    };
    t.pane.on_reply(&text_reply(id, true));
    t.frame(1);
    let text = FileText::Part {
        part: 7,
        parts: 300,
        text: "an invoice".into(),
    };
    let (id, _) = stored_asked(&mut t);
    t.pane.on_reply(&ServiceReply::Text { id, text });
    assert_eq!(t.pane.first_match(false).1, FirstMatch::In(7));
    assert_eq!(t.pane.text().unwrap().marks(7), [(3, 10)]);
}

#[test]
fn a_document_without_stored_text_is_opened_and_a_locked_one_says_so() {
    let mut t = Test::new(subject("a.rtf", false, None));
    t.frame(0);
    let (id, search) = stored_asked(&mut t);
    assert_eq!(search, None);
    let text = FileText::NotText;
    t.pane.on_reply(&ServiceReply::Text { id, text });
    assert!(matches!(
        &t.asked()[..],
        [Ask::Open {
            source: Source::Path(_),
            ..
        }]
    ));

    let mut t = Test::new(subject("a.docx", false, None));
    t.pane.set_locked(true);
    t.frame(0);
    let (id, _) = stored_asked(&mut t);
    let text = FileText::Problem("Stored text is locked.".into());
    t.pane.on_reply(&ServiceReply::Text { id, text });
    t.frame(1);
    assert_eq!(t.pane.problem(), Some("Stored text is locked."));
    t.pane.set_locked(false);
    t.frame(1);
    stored_asked(&mut t);
}

#[test]
fn an_answer_about_the_text_that_does_not_come_is_not_waited_for() {
    let mut t = Test::new(subject("a.docx", true, None));
    t.frame(0);
    t.sent();
    t.frame(400);
    assert!(t.sent().is_empty());
    t.frame(200);
    stored_asked(&mut t);
}
