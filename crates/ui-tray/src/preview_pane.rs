//! What the preview pane shows of the file in focus, without the drawing,
//! so it can be tested without opening a window.
//!
//! The window tells it each frame which file is in focus and how much room
//! there is ([`Pane::update`]), passes on the service's answers, and sends
//! what it collects for the service. A program of its own draws each file
//! ([`preview`]); another file in focus ends it at once.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_protocol::documents::is_document;
use core_protocol::images::{IMAGE_EXTENSIONS, PHOTOSHOP};
use core_protocol::message::{
    FileText, FoundBy, MAX_PREVIEW_SIDE, MAX_TEXT_PART, Mark, MarkTerm, PageMarks, PreviewPicture,
    PreviewView, RequestId, ResultRow, SearchText, ServiceReply, TrayRequest,
};
use core_protocol::sounds::{MusicFacts, is_music};
use core_protocol::videos::{VIDEO_OR_TEXT, VideoFacts, is_video};
use preview::markdown::Document;
use preview::text::{places, words};
use preview::{Ask, Page, Program, Source, Told, unpack};

use crate::model::full_path;
use crate::player::{Player, StartSounds};

/// How long the first drawing waits to hear where the text is.
const TEXT_WAIT: Duration = Duration::from_millis(500);
/// A paired computer is asked once a file has been in focus this long, so
/// that passing over its files asks for none of them.
const PEER_WAIT: Duration = Duration::from_millis(100);
/// The room has to stay the same this long before a page is drawn anew.
const ROOM_WAIT: Duration = Duration::from_millis(120);
/// The room has to be this much larger before a paired computer draws anew.
const PEER_GROWTH: f32 = 1.3;

const CHANGED: &str = "The file has changed since it was shown. Select it again.";
const NO_CONNECTION: &str = "The connection to the CenterSearch service was lost.";

/// The file in focus.
#[derive(Debug, Clone, PartialEq)]
pub struct Subject {
    pub row: ResultRow,
    /// The paired computer that has it; `None`: this one.
    pub machine: Option<String>,
    /// The search shown. Used only for a file found by its text.
    pub search: SearchText,
}

impl Subject {
    /// The file name's ending, in small letters, empty without one; `None`
    /// for what is never opened.
    fn ending(&self) -> Option<String> {
        let row = &self.row;
        let opened = !row.is_dir && !row.cut && !row.offline;
        let ending = row
            .name
            .rsplit_once('.')
            .filter(|(stem, _)| !stem.is_empty());
        opened.then(|| ending.map_or(String::new(), |(_, ending)| ending.to_lowercase()))
    }

    /// An image, a PDF, a video or music. Any other file is shown when it
    /// holds text.
    fn is_drawn(&self) -> bool {
        self.ending().is_some_and(|ending| {
            let image = IMAGE_EXTENSIONS.contains(&ending.as_str()) || ending == PHOTOSHOP;
            image || is_video(&ending) || is_music(&ending)
        })
    }

    /// Its contents tell whether it is a video or a text.
    fn may_be_either(&self) -> bool {
        self.ending().is_some_and(|ending| ending == VIDEO_OR_TEXT)
    }

    /// Its stored text is shown, not what its bytes say.
    fn is_document(&self) -> bool {
        self.ending().is_some_and(|ending| is_document(&ending))
    }

    /// The same text file, perhaps with new contents.
    fn is_same_text(&self, other: &Self) -> bool {
        let is_text = |x: &Self| x.ending().is_some() && !x.is_drawn();
        is_text(self)
            && is_text(other)
            && self.machine == other.machine
            && full_path(&self.row) == full_path(&other.row)
    }

    fn found_by_text(&self) -> Option<&SearchText> {
        self.row.line.as_ref().map(|_| &self.search)
    }
}

/// The program that draws one file, as the pane uses it.
pub trait Draws {
    fn ask(&self, ask: Ask, bytes: Vec<u8>);
    fn told(&self) -> Option<(Told, Vec<u8>)>;
}

impl Draws for Program {
    fn ask(&self, ask: Ask, bytes: Vec<u8>) {
        self.ask_with(ask, bytes);
    }

    fn told(&self) -> Option<(Told, Vec<u8>)> {
        Program::told(self)
    }
}

/// Starts the program for one file.
pub type Start = Box<dyn Fn() -> Box<dyn Draws>>;

/// Starts `centersearch-preview` beside this program; `wake` is called when
/// it told something.
pub fn beside_this_program(wake: impl Fn() + Send + Sync + 'static) -> Start {
    let place: PathBuf = preview::place(&std::env::current_exe().unwrap_or_default());
    let wake = Arc::new(wake);
    Box::new(move || {
        let wake = Arc::clone(&wake);
        Box::new(Program::start(place.clone(), move || wake()))
    })
}

/// A drawn page or image: three bytes for each pixel.
#[derive(Debug, Clone, PartialEq)]
pub struct Picture {
    /// Another number for each drawing.
    pub number: u64,
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// The text of a file, in parts, of which those near the view are here.
#[derive(Default)]
pub struct Text {
    /// Another number for each file.
    pub number: u64,
    pub parts: u32,
    /// It can be shown formatted.
    pub markdown: bool,
    here: BTreeMap<u32, String>,
    /// Those of them from before the file changed, read again when in view.
    former: BTreeSet<u32>,
    /// Parts asked of the program or the paired computer.
    asked: BTreeSet<u32>,
    document_asked: bool,
    document: Option<Document>,
    /// Too large to be sent whole: each part is asked of the service.
    from_service: bool,
    /// What is looked for in it, and where it is.
    terms: Vec<MarkTerm>,
    marks: BTreeMap<u32, Ranges>,
    /// The same in the blocks, by the block and the text in it.
    block_marks: BTreeMap<(usize, usize), Ranges>,
}

/// Where matches are in a text, in bytes.
type Ranges = Vec<(usize, usize)>;

/// Where the first match in a text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FirstMatch {
    /// It is still looked for.
    Awaited,
    Nowhere,
    /// In this part, or in a block of a file shown formatted.
    In(usize),
}

impl Text {
    pub fn part(&self, part: u32) -> Option<&str> {
        self.here.get(&part).map(String::as_str)
    }

    pub fn document(&self) -> Option<&Document> {
        self.document.as_ref()
    }

    /// Where the matches in a part are.
    pub fn marks(&self, part: u32) -> &[(usize, usize)] {
        self.marks.get(&part).map_or(&[], Vec::as_slice)
    }

    /// Where they are in a text of a block ([`Block::texts`]).
    ///
    /// [`Block::texts`]: preview::markdown::Block::texts
    pub fn block_marks(&self, block: usize, text: usize) -> &[(usize, usize)] {
        let marks = self.block_marks.get(&(block, text));
        marks.map_or(&[], Vec::as_slice)
    }

    /// The first text with a match in a block.
    pub fn text_marked(&self, block: usize) -> Option<usize> {
        let mut texts = self.block_marks.range((block, 0)..(block + 1, 0));
        texts.next().map(|((_, text), _)| *text)
    }

    fn look_for(&mut self, terms: &[MarkTerm]) {
        if self.terms != terms {
            self.terms = terms.to_vec();
            let marks = |(part, text): (&u32, &String)| (*part, places(text, terms));
            self.marks = self.here.iter().map(marks).collect();
            self.mark_blocks();
        }
    }

    fn mark_blocks(&mut self) {
        self.block_marks.clear();
        let Some(document) = self.document.as_ref().filter(|_| !self.terms.is_empty()) else {
            return;
        };
        // A phrase may be told apart by the signs a formatted text leaves
        // out: its words are marked then.
        for terms in [self.terms.clone(), words(&self.terms)] {
            for (n, block) in document.blocks.iter().enumerate() {
                for (m, text) in block.texts().enumerate() {
                    let text: String = text.iter().map(|span| span.text.as_str()).collect();
                    let found = places(&text, &terms);
                    if !found.is_empty() {
                        self.block_marks.insert((n, m), found);
                    }
                }
            }
            if !self.block_marks.is_empty() {
                return;
            }
        }
    }
}

/// Parts kept on either side of the view.
const KEPT: u32 = 3;

/// One file's preview.
#[derive(Default)]
struct Shown {
    program: Option<Box<dyn Draws>>,
    since: Option<Instant>,
    /// Waiting for the service to say where the text is.
    text_asked: Option<RequestId>,
    /// Waiting for a scanned page to be read again.
    page_asked: Option<(RequestId, u32)>,
    /// Waiting for the paired computer's drawing, or for a text.
    peer_asked: Option<RequestId>,
    /// The part of a text it is asked for; `None`: the whole text.
    asked_part: Option<u32>,
    /// No text is stored of the document: the file itself is opened.
    not_stored: bool,
    /// The program looks for the first match in a text.
    finding: bool,
    /// The part it is in.
    first: Option<u32>,
    by: FoundBy,
    /// The first drawing was asked for.
    begun: bool,
    /// The program draws now.
    drawing: bool,
    /// The page it was last asked for; `None`: the first match, which it
    /// finds itself.
    wanted: Option<u32>,
    /// The page the paired computer was last asked for.
    peer_wanted: Option<u32>,
    /// The room the last drawing was asked for.
    room: (u32, u32),
    /// The room as last told, and since when.
    room_now: Option<((u32, u32), Instant)>,
    pages: Option<u32>,
    page: u32,
    /// The page the picture on screen is of.
    picture_page: u32,
    /// The page of the picture the paired computer sent last.
    peer_page: u32,
    picture: Option<Picture>,
    text: Option<Text>,
    /// The file holds something else than text.
    not_text: bool,
    /// Its contents tell that it is a video or music.
    is_video: bool,
    video: Option<VideoFacts>,
    music: Option<MusicFacts>,
    /// It is music without a cover: there is no picture to wait for.
    no_cover: bool,
    has_sound: bool,
    /// Since it was first played, or gone to a place in it.
    player: Option<Player>,
    /// Marks by page; an image has one page.
    marks: BTreeMap<u32, Vec<Mark>>,
    found: Vec<u32>,
    scans: Vec<u32>,
    /// Scanned pages read again without a match.
    missed: BTreeSet<u32>,
    /// Every page was looked through.
    looked: bool,
    /// A match is being gone to: forwards or back.
    seeking: Option<bool>,
    problem: Option<String>,
    note: Option<String>,
    /// The service was lost before the paired computer answered.
    lost: bool,
}

pub struct Pane {
    start: Start,
    sounds: StartSounds,
    /// Of videos and music, from 0 to 1.
    volume: f32,
    subject: Option<Subject>,
    shown: Shown,
    outbox: Vec<TrayRequest>,
    next_id: RequestId,
    next_picture: u64,
    /// Another number for each file and search: the first match is gone to
    /// once.
    look: u64,
    locked: bool,
}

impl Pane {
    pub fn new(start: Start, sounds: StartSounds, volume: f32) -> Self {
        Self {
            start,
            sounds,
            volume,
            subject: None,
            shown: Shown::default(),
            outbox: Vec::new(),
            next_id: 0,
            next_picture: 0,
            look: 0,
            locked: false,
        }
    }

    pub fn subject(&self) -> Option<&Subject> {
        self.subject.as_ref()
    }

    pub fn picture(&self) -> Option<&Picture> {
        self.shown.picture.as_ref()
    }

    pub fn text(&self) -> Option<&Text> {
        self.shown.text.as_ref()
    }

    /// The parts of the text in view: they and the ones beside them are
    /// loaded, those far from them forgotten.
    pub fn need_parts(&mut self, first: u32, last: u32) {
        let Some(text) = &mut self.shown.text else {
            return;
        };
        if self.shown.problem.is_some() || text.parts == 0 {
            return;
        }
        let end = text.parts - 1;
        let (first, last) = (first.min(end), last.min(end));
        let kept = first.saturating_sub(KEPT)..=last.saturating_add(KEPT);
        text.here.retain(|part, _| kept.contains(part));
        text.marks.retain(|part, _| kept.contains(part));
        text.former.retain(|part| kept.contains(part));
        // Those in view come first.
        let beside = [last.saturating_add(1).min(end), first.saturating_sub(1)];
        for part in (first..=last).chain(beside) {
            let is_here = text.here.contains_key(&part) && !text.former.contains(&part);
            if is_here || text.asked.contains(&part) {
                continue;
            }
            if !text.from_service {
                if let Some(program) = &self.shown.program {
                    text.asked.insert(part);
                    program.ask(Ask::Text { part }, Vec::new());
                }
            } else if self.shown.peer_asked.is_none() {
                // The service answers one thing at a time.
                text.asked.insert(part);
                self.ask_text(Some(part));
                return;
            }
        }
    }

    /// The file is to be shown formatted.
    pub fn need_document(&mut self) {
        let s = &mut self.shown;
        if let (Some(text), Some(program)) = (&mut s.text, &s.program)
            && text.markdown
            && !text.document_asked
        {
            text.document_asked = true;
            program.ask(Ask::Markdown, Vec::new());
        }
    }

    /// The number of what is looked for, and where the text has it first.
    pub fn first_match(&self, formatted: bool) -> (u64, FirstMatch) {
        let s = &self.shown;
        let first = match &s.text {
            _ if self.text_awaited() || s.finding => FirstMatch::Awaited,
            Some(text) if formatted => {
                let block = text.block_marks.keys().next();
                block.map_or(FirstMatch::Nowhere, |(block, _)| FirstMatch::In(*block))
            }
            _ => s
                .first
                .map_or(FirstMatch::Nowhere, |part| FirstMatch::In(part as usize)),
        };
        (self.look, first)
    }

    /// The service is to say what the text was found by.
    fn text_awaited(&self) -> bool {
        let s = &self.shown;
        s.text_asked.is_some() && s.since.is_some_and(|since| since.elapsed() < TEXT_WAIT)
    }

    /// The places to mark on the picture.
    pub fn marks(&self) -> &[Mark] {
        let s = &self.shown;
        let marks = s.marks.get(&s.page).filter(|_| s.picture_page == s.page);
        marks.map_or(&[], Vec::as_slice)
    }

    /// The file shown is drawn: by its name, or as its contents told.
    fn is_drawn(&self) -> bool {
        self.shown.is_video || self.subject.as_ref().is_some_and(Subject::is_drawn)
    }

    /// The length and size of the video shown.
    pub fn video(&self) -> Option<VideoFacts> {
        self.shown.video
    }

    /// What the music shown says of itself.
    pub fn music(&self) -> Option<&MusicFacts> {
        self.shown.music.as_ref()
    }

    /// It is music without a cover.
    pub fn no_cover(&self) -> bool {
        self.shown.no_cover
    }

    /// The length of the video or music shown, in milliseconds; 0 when the
    /// file does not say.
    pub fn length(&self) -> u64 {
        let music = self.shown.music.as_ref().map(|music| music.length);
        let video = self.shown.video.map(|video| video.length);
        music.or(video).unwrap_or(0)
    }

    /// It can be played: a video or music of this computer that is open.
    pub fn can_play(&self) -> bool {
        let s = &self.shown;
        (s.video.is_some() || s.music.is_some()) && s.program.is_some() && !self.is_from_peer()
    }

    fn is_from_peer(&self) -> bool {
        self.subject.as_ref().is_some_and(|x| x.machine.is_some())
    }

    pub fn has_sound(&self) -> bool {
        self.shown.has_sound
    }

    pub fn playing(&self) -> bool {
        self.shown.player.as_ref().is_some_and(Player::playing)
    }

    /// Playing stopped because the sound device went away.
    pub fn sound_gone(&self) -> bool {
        self.shown.player.as_ref().is_some_and(Player::sound_gone)
    }

    /// The place in the video or music, in milliseconds; `None` before it
    /// was played.
    pub fn played_at(&self, now: Instant) -> Option<u64> {
        self.shown.player.as_ref().map(|p| p.at(now))
    }

    /// Plays or pauses the video or music.
    pub fn play(&mut self, on: bool, now: Instant) {
        if on && self.shown.player.is_none() {
            self.go_to_time(0, now);
        }
        if let Some(player) = &mut self.shown.player {
            let ask = player.play(on, now);
            self.tell_program(ask);
        }
    }

    /// Goes to a place in the video or music, in milliseconds.
    pub fn go_to_time(&mut self, at: u64, now: Instant) {
        if !self.can_play() {
            return;
        }
        let (volume, room) = (self.volume, self.shown.room);
        let player = self.shown.player.get_or_insert_with(|| Player::new(volume));
        let ask = player.go(at, room, now);
        self.tell_program(Some(ask));
    }

    fn tell_program(&self, ask: Option<Ask>) {
        if let (Some(ask), Some(program)) = (ask, &self.shown.program) {
            program.ask(ask, Vec::new());
        }
    }

    pub fn volume(&self) -> f32 {
        self.volume
    }

    pub fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
        if let Some(player) = &mut self.shown.player {
            player.volume(volume);
        }
    }

    /// Why nothing is shown.
    pub fn problem(&self) -> Option<&str> {
        self.shown.problem.as_deref()
    }

    /// What could not be marked, and why.
    pub fn note(&self) -> Option<&str> {
        self.shown.note.as_deref()
    }

    /// Something is still being loaded, looked for or read.
    pub fn loading(&self) -> bool {
        let s = &self.shown;
        if self.subject.as_ref().is_none_or(|x| x.ending().is_none()) {
            return false;
        }
        if !self.is_drawn() {
            return s.problem.is_none() && s.text.is_none() && !s.not_text;
        }
        let drawing = !s.no_cover && (s.picture.is_none() || s.drawing);
        s.problem.is_none() && (drawing || s.peer_asked.is_some() || s.page_asked.is_some())
    }

    /// The page shown and how many there are, of a PDF.
    pub fn pages(&self) -> Option<(u32, u32)> {
        let pages = self.shown.pages.filter(|n| *n > 0)?;
        Some((self.shown.page, pages))
    }

    pub fn take_outbox(&mut self) -> Vec<TrayRequest> {
        std::mem::take(&mut self.outbox)
    }

    /// The pane is turned off, or nothing is in focus.
    pub fn clear(&mut self) {
        let s = &self.shown;
        let page = s.page_asked.map(|(id, _)| id);
        if let Some(id) = s.text_asked.or(page).or(s.peer_asked) {
            self.outbox.push(TrayRequest::StopPreview { id });
        }
        self.shown = Shown::default();
        self.subject = None;
    }

    fn id(&mut self) -> RequestId {
        self.next_id += 1;
        self.next_id
    }

    /// Called every frame with the file in focus and the room for it, in
    /// pixels. The time after which to call it again, when that matters.
    pub fn update(
        &mut self,
        subject: Option<Subject>,
        room: (u32, u32),
        now: Instant,
    ) -> Option<Duration> {
        if self.subject != subject {
            let same = self.subject.as_ref().zip(subject.as_ref());
            let same = same.filter(|(old, new)| old.is_same_text(new));
            let changed = same.is_none_or(|(old, new)| {
                old.row != new.row || old.found_by_text() != new.found_by_text()
            });
            // A text that changed stays in view until it is read again.
            let former = self.shown.text.take().filter(|_| same.is_some());
            if changed {
                if same.is_none_or(|(old, new)| old.search != new.search) {
                    self.look += 1;
                }
                self.clear();
                self.subject = subject;
                self.shown.text = former.map(|mut text| {
                    text.former = text.here.keys().copied().collect();
                    text.asked.clear();
                    text.document_asked = false;
                    text.from_service = false;
                    text
                });
                self.begin(now);
            } else {
                self.subject = subject;
                self.shown.text = former;
            }
        }
        while let Some((told, bytes)) = self.shown.program.as_ref().and_then(|p| p.told()) {
            self.on_told(told, bytes, now);
        }
        let side = |n: u32| n.clamp(1, MAX_PREVIEW_SIDE);
        self.fit((side(room.0), side(room.1)), now);
        if !self.shown.begun && self.asks_for_text() {
            let waited = now - self.shown.since.unwrap_or(now);
            let next = [PEER_WAIT, TEXT_WAIT].into_iter().find(|at| *at > waited);
            return Some(next.map_or(Duration::ZERO, |at| at - waited));
        }
        if let Some(player) = &mut self.shown.player {
            let (ask, picture, again) = player.frame((side(room.0), side(room.1)), now);
            if let Some(picture) = picture {
                self.shown.picture = Some(picture);
                self.shown.drawing = false;
            }
            self.tell_program(ask);
            if again.is_some() {
                return again;
            }
        }
        let changed = |(_, since): (_, Instant)| (now == since).then_some(ROOM_WAIT);
        self.shown.room_now.and_then(changed)
    }

    /// The text comes from the service: a paired computer's, or what is
    /// stored of a document.
    fn asks_for_text(&self) -> bool {
        let asks = |x: &Subject| {
            let stored = x.is_document() && !self.shown.not_stored;
            x.ending().is_some() && (x.machine.is_some() || stored)
        };
        !self.is_drawn() && self.subject.as_ref().is_some_and(asks)
    }

    fn begin(&mut self, now: Instant) {
        self.shown.since = Some(now);
        let Some(subject) = self.subject.clone() else {
            return;
        };
        let Some(ending) = subject.ending() else {
            return;
        };
        // A paired computer says itself where a picture's match is.
        if subject.machine.is_some() && !self.asks_for_text() {
            return;
        }
        let path = full_path(&subject.row);
        if !self.asks_for_text() {
            self.open(path.clone(), &ending);
        }
        if let Some(search) = subject.found_by_text() {
            let id = self.id();
            self.shown.text_asked = Some(id);
            self.shown.seeking = Some(true);
            self.outbox.push(TrayRequest::PreviewText {
                id,
                path,
                search: search.clone(),
            });
        }
    }

    /// Starts the program with a file of this computer.
    fn open(&mut self, path: String, ending: &str) {
        let program = (self.start)();
        let open = Ask::Open {
            source: Source::Path(path),
            ending: ending.to_owned(),
        };
        program.ask(open, Vec::new());
        self.shown.program = Some(program);
    }

    /// Starts it again after a page that could not be drawn ended it.
    fn open_again(&mut self) {
        let Some(subject) = self.subject.clone() else {
            return;
        };
        if let Some(ending) = subject.ending() {
            self.open(full_path(&subject.row), &ending);
            self.find();
        }
    }

    /// Tells the program what to mark, and to look for it in all pages when
    /// that is not done.
    fn find(&mut self) {
        let is_text = !self.is_drawn();
        let s = &mut self.shown;
        if let Some(program) = s.program.as_ref().filter(|_| !s.by.terms.is_empty()) {
            let find = Ask::Find {
                terms: s.by.terms.clone(),
                parts: s.by.parts.clone(),
                of: s.by.of,
                pages: !s.looked,
            };
            program.ask(find, Vec::new());
            s.finding = is_text;
        }
    }

    /// Asks for the first drawing, and for another when the room changed.
    fn fit(&mut self, room: (u32, u32), now: Instant) {
        if self.asks_for_text() {
            let peer = self.is_from_peer();
            let s = &mut self.shown;
            let waited = s.since.map_or(Duration::ZERO, |since| now - since);
            let known = s.text_asked.is_none() || waited >= TEXT_WAIT;
            if !s.begun && known && (!peer || waited >= PEER_WAIT) {
                s.begun = true;
                // The service answers one thing at a time.
                s.text_asked = None;
                self.ask_text(None);
            }
            return;
        }
        if !self.is_drawn() {
            return;
        }
        let peer = self.is_from_peer();
        let playing = self.playing();
        let s = &mut self.shown;
        if s.problem.is_some() {
            return;
        }
        if s.room_now.is_none_or(|(r, _)| r != room) {
            s.room_now = Some((room, now));
        }
        let waited = s.since.map_or(Duration::ZERO, |since| now - since);
        if !s.begun {
            let ready = if peer {
                waited >= PEER_WAIT
            } else {
                s.text_asked.is_none() || waited >= TEXT_WAIT
            };
            if ready {
                s.begun = true;
                s.room = room;
                if peer {
                    self.ask_peer(None);
                } else {
                    self.show(Page::FirstMatch);
                }
            }
            return;
        }
        // Only a video's pictures come with playing.
        let music = s.music.is_some();
        if playing && !music {
            // Each picture is asked for in the room there is.
            s.room = room;
            return;
        }
        let settled = s
            .room_now
            .is_some_and(|(_, since)| now - since >= ROOM_WAIT);
        if room == s.room || !settled || s.drawing || s.peer_asked.is_some() || s.picture.is_none()
        {
            return;
        }
        let grown = |now: u32, was: u32| now as f32 >= was as f32 * PEER_GROWTH;
        if !peer {
            s.room = room;
            // The picture kept there may lie ahead of the one shown.
            match s.player.as_ref().filter(|p| !music && !p.ended(now)) {
                Some(player) => {
                    let at = player.at(now);
                    self.go_to_time(at, now);
                }
                None => self.show(Page::Number(self.shown.page)),
            }
        } else if grown(room.0, s.room.0) || grown(room.1, s.room.1) {
            s.room = room;
            self.ask_peer(Some(self.shown.page));
        }
    }

    fn show(&mut self, page: Page) {
        let s = &mut self.shown;
        if let Some(program) = &s.program {
            s.drawing = true;
            s.wanted = match page {
                Page::Number(n) => Some(n),
                Page::FirstMatch => None,
            };
            let ask = Ask::Show {
                page,
                width: s.room.0,
                height: s.room.1,
                as_jpeg: false,
            };
            program.ask(ask, Vec::new());
        }
    }

    fn ask_peer(&mut self, page: Option<u32>) {
        let Some(subject) = self.subject.clone() else {
            return;
        };
        let id = self.id();
        self.shown.peer_asked = Some(id);
        self.shown.peer_wanted = page;
        // The service answers one thing at a time.
        self.shown.page_asked = None;
        self.outbox.push(TrayRequest::PreviewFrom {
            id,
            machine: subject.machine.clone().unwrap_or_default(),
            view: PreviewView {
                path: full_path(&subject.row),
                page,
                width: self.shown.room.0,
                height: self.shown.room.1,
                search: subject.found_by_text().cloned(),
            },
        });
    }

    /// Asks the service for a text: all of it, or a part of a larger one.
    fn ask_text(&mut self, part: Option<u32>) {
        let Some(subject) = self.subject.clone() else {
            return;
        };
        let id = self.id();
        self.shown.peer_asked = Some(id);
        self.shown.asked_part = part;
        self.outbox.push(TrayRequest::ReadText {
            id,
            machine: subject.machine.clone().unwrap_or_default(),
            path: full_path(&subject.row),
            part,
            search: subject.found_by_text().cloned(),
        });
    }

    fn on_service_text(&mut self, text: FileText) {
        match text {
            FileText::Problem(why) => self.fail(why),
            FileText::NotText if self.shown.asked_part.is_some() => self.fail(CHANGED.into()),
            FileText::NotText if self.subject.as_ref().is_some_and(Subject::may_be_either) => {
                self.shown.is_video = true;
                self.shown.begun = false;
            }
            FileText::NotText if !self.is_from_peer() => {
                self.shown.not_stored = true;
                self.open_again();
            }
            FileText::NotText => self.not_text(),
            FileText::Whole(text) => {
                // From here on it is as a text file of this computer.
                let subject = self.subject.as_ref().filter(|x| !x.is_document());
                let ending = subject.and_then(Subject::ending);
                let program = (self.start)();
                let open = Ask::Open {
                    source: Source::Bytes,
                    ending: ending.unwrap_or_default(),
                };
                program.ask(open, text.into_bytes());
                self.shown.program = Some(program);
                self.find();
            }
            FileText::Part { part, parts, text } => {
                let asked = self.shown.asked_part;
                if part != asked.unwrap_or(part) {
                    self.fail(CHANGED.into());
                    return;
                }
                if asked.is_none() {
                    self.opened(parts, false, true);
                    // The first one sent is the first with a match.
                    let found = !self.shown.by.terms.is_empty();
                    self.shown.first = found.then_some(part);
                }
                self.on_part(part, text);
            }
        }
    }

    fn opened(&mut self, parts: u32, markdown: bool, from_service: bool) {
        self.next_picture += 1;
        let text = self.shown.text.get_or_insert_with(|| Text {
            number: self.next_picture,
            ..Text::default()
        });
        (text.parts, text.markdown, text.from_service) = (parts, markdown, from_service);
        if self.shown.text_asked.is_none() {
            text.look_for(&self.shown.by.terms);
        }
    }

    fn not_text(&mut self) {
        self.shown.not_text = true;
        self.shown.program = None;
        self.shown.text = None;
    }

    fn on_part(&mut self, part: u32, read: String) {
        if let Some(text) = &mut self.shown.text {
            text.asked.remove(&part);
            text.former.remove(&part);
            text.marks.insert(part, places(&read, &text.terms));
            text.here.insert(part, read);
        }
    }

    fn on_told(&mut self, told: Told, bytes: Vec<u8>, now: Instant) {
        let peer = self.subject.as_ref().is_some_and(|x| x.machine.is_some());
        let s = &mut self.shown;
        match told {
            // Of a paired computer's file it draws only the picture sent.
            Told::Opened { .. } if peer => {}
            Told::Opened { pages } => s.pages = Some(pages),
            Told::Found { found, .. } if s.finding => {
                (s.finding, s.first) = (false, found.first().copied());
            }
            Told::Found { found, scans, done } => {
                (s.found, s.scans, s.looked) = (found, scans, done);
                self.seek_on();
            }
            Told::Picture {
                page,
                width,
                height,
                marks,
            } => {
                // Another page was asked for meanwhile.
                if s.wanted.is_some_and(|wanted| wanted != page) {
                    return;
                }
                s.drawing = false;
                if width == 0 || bytes.len() != width as usize * height as usize * 3 {
                    s.problem = Some(preview::STOPPED.into());
                    return;
                }
                s.page = if peer { s.peer_page } else { page };
                s.picture_page = s.page;
                if !peer && s.pages != Some(0) && !marks.is_empty() {
                    s.marks.insert(page, marks);
                }
                self.next_picture += 1;
                s.picture = Some(Picture {
                    number: self.next_picture,
                    width,
                    height,
                    pixels: bytes,
                });
                self.arrived();
            }
            Told::Text { parts, markdown } => self.opened(parts, markdown, false),
            Told::NotText => self.not_text(),
            Told::TextPart { .. } if bytes.len() > MAX_TEXT_PART => {
                self.fail(preview::STOPPED.into());
            }
            Told::TextPart { part } => {
                self.on_part(part, String::from_utf8(bytes).unwrap_or_default());
            }
            Told::Markdown => match (&mut s.text, unpack::<Document>(&bytes)) {
                (Some(text), Some(document)) if document.fits() => {
                    text.document = Some(document);
                    text.mark_blocks();
                }
                _ => self.fail(preview::STOPPED.into()),
            },
            Told::WholeText => {}
            Told::Video { facts, sound } => {
                (s.video, s.has_sound, s.is_video) = (Some(facts), sound, true);
                s.pages = Some(0);
                s.text = None;
            }
            Told::Music { facts, cover } => {
                (s.music, s.has_sound, s.is_video) = (Some(facts), true, true);
                s.pages = Some(0);
                s.text = None;
                s.no_cover = !cover;
            }
            Told::Frame {
                run,
                at,
                width,
                height,
            } => {
                if width == 0 || bytes.len() != width as usize * height as usize * 3 {
                    self.fail(preview::STOPPED.into());
                    return;
                }
                self.next_picture += 1;
                let picture = Picture {
                    number: self.next_picture,
                    width,
                    height,
                    pixels: bytes,
                };
                if let Some(player) = &mut s.player {
                    player.on_picture(run, at, picture);
                }
            }
            Told::Sound { run } => {
                if let Some(player) = &mut s.player {
                    player.on_sound(run, bytes, &self.sounds);
                }
            }
            Told::Ready { run, until } => {
                if let Some(player) = &mut s.player {
                    player.on_ready(run, until, false, now);
                }
            }
            Told::Over { run, at } => {
                if let Some(player) = &mut s.player {
                    player.on_ready(run, at, true, now);
                }
            }
            Told::Failed(why) => self.fail(why),
        }
    }

    fn fail(&mut self, why: String) {
        let s = &mut self.shown;
        s.program = None;
        s.player = None;
        s.drawing = false;
        s.picture = None;
        s.problem = Some(why);
    }

    /// A page is shown: one with a match ends the way to it, a scanned one
    /// that may hold it is read again.
    fn arrived(&mut self) {
        let s = &mut self.shown;
        // Another page is on its way: asking now would end that.
        if s.peer_asked.is_some() {
            return;
        }
        let page = s.page;
        if s.found.contains(&page) {
            s.seeking = None;
        } else if s.scans.contains(&page)
            && !s.missed.contains(&page)
            && !s.marks.contains_key(&page)
            && s.page_asked.is_none()
        {
            let Some(subject) = self.subject.clone() else {
                return;
            };
            let id = self.id();
            self.shown.page_asked = Some((id, page));
            self.outbox.push(TrayRequest::PreviewPage {
                id,
                machine: subject.machine.clone().unwrap_or_default(),
                path: full_path(&subject.row),
                page,
                search: subject.search,
            });
        }
    }

    /// An answer of the service; `false` when it is not about a preview.
    pub fn on_reply(&mut self, reply: &ServiceReply) -> bool {
        match reply {
            ServiceReply::PreviewText { id, found } => {
                if self.shown.text_asked == Some(*id) {
                    self.shown.text_asked = None;
                    self.on_text(found.clone());
                }
            }
            ServiceReply::PreviewMarks { id, page } => {
                if let Some((_, number)) = self.shown.page_asked.filter(|(asked, _)| asked == id) {
                    self.shown.page_asked = None;
                    self.on_marks(number, page.clone());
                }
            }
            ServiceReply::Preview { id, preview } => {
                if self.shown.peer_asked == Some(*id) {
                    self.shown.peer_asked = None;
                    self.on_peer(preview.clone());
                }
            }
            ServiceReply::Text { id, text } => {
                if self.shown.peer_asked == Some(*id) {
                    self.shown.peer_asked = None;
                    self.on_service_text(text.clone());
                }
            }
            _ => return false,
        }
        true
    }

    /// The service is gone: what it was asked for does not come.
    pub fn disconnected(&mut self) {
        self.shown.text_asked = None;
        let page = self.shown.page_asked.take();
        if self.shown.peer_asked.take().is_some() {
            self.shown.lost = true;
            self.fail(NO_CONNECTION.into());
        } else if page.is_some() && self.is_from_peer() {
            self.shown.lost = true;
        }
    }

    /// The paired computer whose answer was lost with the service; `None`
    /// in it: the service's own.
    pub fn waits_for(&self) -> Option<Option<&str>> {
        let subject = self.subject.as_ref().filter(|_| self.shown.lost)?;
        Some(subject.machine.as_deref())
    }

    /// Whether the stored text is locked, each frame. Once it no longer is,
    /// a document that was not shown is asked for anew.
    pub fn set_locked(&mut self, locked: bool) {
        let opened = std::mem::replace(&mut self.locked, locked) && !locked;
        if opened && self.shown.problem.is_some() && self.asks_for_text() {
            self.clear();
        }
    }

    /// That computer is there again: the next frame asks it anew.
    pub fn ask_again(&mut self) {
        self.clear();
    }

    fn on_text(&mut self, by: FoundBy) {
        let s = &mut self.shown;
        if let Some(text) = &mut s.text {
            text.look_for(&by.terms);
        }
        if by.terms.is_empty() {
            s.seeking = None;
            return;
        }
        if !by.marks.is_empty() {
            s.marks.insert(0, by.marks.clone());
        }
        s.by = by;
        self.find();
        let s = &self.shown;
        // It came after the first drawing: the first match is gone to.
        if s.begun && s.seeking.is_some() && s.pages != Some(0) {
            self.show(Page::FirstMatch);
        }
    }

    fn on_marks(&mut self, page: u32, read: PageMarks) {
        let s = &mut self.shown;
        if !read.problem.is_empty() {
            s.note = Some(read.problem);
            s.seeking = None;
        } else if read.marks.is_empty() {
            s.missed.insert(page);
            self.seek_on();
        } else {
            s.marks.insert(page, read.marks);
            s.seeking = None;
        }
    }

    fn on_peer(&mut self, drawn: PreviewPicture) {
        if !drawn.problem.is_empty() {
            // The buttons go on from the page that failed.
            if let Some(page) = self.shown.peer_wanted {
                self.shown.page = page;
            }
            self.fail(drawn.problem);
            return;
        }
        let s = &mut self.shown;
        // The matches are named with the first drawing only.
        if s.pages.is_none() {
            (s.found, s.scans) = (drawn.found, drawn.scans);
            s.looked = true;
            s.seeking = (!s.found.is_empty() || !s.scans.is_empty()).then_some(true);
        }
        s.pages = Some(drawn.pages);
        s.video = drawn.video;
        s.music = drawn.music.map(|music| *music);
        s.peer_page = drawn.page;
        if !drawn.marks.is_empty() {
            s.marks.insert(drawn.page, drawn.marks);
        }
        if drawn.picture.is_empty() {
            s.no_cover = true;
            return;
        }
        // What another computer sent is read by the program, not here.
        let program = (self.start)();
        let open = Ask::Open {
            source: Source::Bytes,
            ending: "jpg".into(),
        };
        program.ask(open, drawn.picture);
        s.program = Some(program);
        self.show(Page::Number(0));
    }

    /// The nearest page with a match, or that may have one, after the one
    /// shown or before it.
    fn match_beside(&self, forwards: bool) -> Option<u32> {
        let s = &self.shown;
        let pages = s.found.iter().chain(&s.scans).copied();
        let pages = pages.filter(|p| !s.missed.contains(p));
        if forwards {
            pages.filter(|p| *p > s.page).min()
        } else {
            pages.filter(|p| *p < s.page).max()
        }
    }

    pub fn has_match(&self, forwards: bool) -> bool {
        self.match_beside(forwards).is_some()
    }

    /// Whether pages with matches are known or still looked for.
    pub fn has_matches(&self) -> bool {
        let s = &self.shown;
        let known = s.found.iter().chain(&s.scans);
        s.pages.is_some_and(|n| n > 1) && known.into_iter().any(|p| !s.missed.contains(p))
    }

    /// The page shown held no match: on to the next that may.
    fn seek_on(&mut self) {
        let s = &self.shown;
        let Some(forwards) = s.seeking else { return };
        if !s.missed.contains(&s.page) || s.drawing || s.page_asked.is_some() {
            return;
        }
        match self.match_beside(forwards) {
            Some(page) => self.go(page),
            None if s.looked => self.shown.seeking = None,
            None => {}
        }
    }

    /// "Next match" and "Previous match".
    pub fn go_to_match(&mut self, forwards: bool) {
        if let Some(page) = self.match_beside(forwards) {
            self.shown.seeking = Some(forwards);
            self.go(page);
        }
    }

    /// The page buttons.
    pub fn go_to_page(&mut self, page: u32) {
        if self.shown.pages.is_some_and(|n| page < n) {
            self.shown.seeking = None;
            self.go(page);
        }
    }

    fn go(&mut self, page: u32) {
        if let Some((id, _)) = self.shown.page_asked.take() {
            self.outbox.push(TrayRequest::StopPreview { id });
        }
        self.shown.note = None;
        self.shown.problem = None;
        let peer = self.subject.as_ref().is_some_and(|x| x.machine.is_some());
        if peer {
            self.ask_peer(Some(page));
        } else {
            if self.shown.program.is_none() {
                self.open_again();
            }
            self.shown.page = page;
            self.show(Page::Number(page));
        }
    }
}

#[cfg(test)]
#[path = "preview_pane_tests.rs"]
mod tests;
