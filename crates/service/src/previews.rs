//! The preview pane's part of the service: where in a file the text is that
//! it was found by, reading a scanned page again for that, and drawing files
//! of the index for paired machines.
//!
//! Files are read by `centersearch-preview`, started shut in as plugins are.
//! Nothing of them is written to disk or to the log.

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ai_runtime::folders::{image_extension, is_separator, name_of};
use ai_runtime::hand::{self, Refused};
use core_protocol::documents::is_document;
use core_protocol::images::PHOTOSHOP;
use core_protocol::message::{
    FileText, FoundBy, MAX_MARK_TERMS, MAX_MARKS, MAX_PREVIEW_PAGES, MAX_SHORTCUT_TEXT,
    MAX_TEXT_PART, MAX_WHOLE_TEXT, Mark, MarkTerm, NetworkAccess, PageMarks, PeerReply,
    PeerRequest, PreviewPicture, PreviewView, Query, RequestId, RowRange, SearchText, ServiceReply,
    Sort, SortKey, TrayRequest, WorkerTask, WorkerToService,
};
use core_protocol::sounds::is_music;
use core_protocol::videos::{VIDEO_OR_TEXT, may_be_video};

use index_store::{EntryFilter, EntryView, SearchRequest};
use media_db::{Line, TextRecord};
use net_peer::Caller;
use preview::text::{places, words};
use preview::{Ask, Page, STOPPED, Source, Told};

use crate::plugins::{Card, LaunchSpec, Launched, Process, launch, network_shut};
use crate::text_search::Terms;
use crate::{Shared, images, own_files, peers, requests};

const NOT_INDEXED: &str = "The file is not in the index, or its drive is not connected.";
const NOT_OPENED: &str =
    "The file could not be opened. Check that its drive is connected and that you may open it.";
const OWN_FILE: &str = "This is one of CenterSearch's own files, which are not shown.";
const NOT_DRAWN: &str = "There is no preview for files of this kind.";
const TEXT_LOCKED: &str =
    "Stored text is locked. Unlock it in Settings > Plugins to see the text of this file.";
const CHANGED: &str = "The file has changed since it was shown. Select it again.";
const NO_OCR: &str =
    "Text on a scanned page is marked by the OCR plugin. Enable it in Settings > Plugins.";
const NOT_READ: &str =
    "The OCR plugin could not read this page. Select the file again to try once more.";
/// The preview is no longer wanted: nobody sees this.
const NOT_WANTED: &str = "Stopped.";
/// How often a wait looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(20);
/// How long another machine may take for one file.
const PEER_LIMIT: Duration = Duration::from_secs(600);
/// How long another machine may take to be told that a preview is over.
const STOP_LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(crate) struct Previews {
    /// The preview each paired machine waits for, by the number it gave it.
    machines: Mutex<HashMap<String, (RequestId, Arc<AtomicBool>)>>,
    /// Which of the programs' own names are taken.
    slots: Arc<Mutex<Vec<bool>>>,
    /// Numbers for what this computer asks of others.
    next: AtomicU64,
}

fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Previews {
    /// A machine asks for a preview: the one it waited for is over.
    fn begin(&self, machine: &str, id: RequestId) -> Arc<AtomicBool> {
        let cancel = Arc::new(AtomicBool::new(false));
        let mut machines = lock(&self.machines);
        if let Some((_, before)) = machines.insert(machine.to_owned(), (id, cancel.clone())) {
            before.store(true, Ordering::Relaxed);
        }
        cancel
    }

    /// A preview was answered. Known by its flag: a machine that started
    /// again counts from the first number again.
    fn answered(&self, machine: &str, cancel: &Arc<AtomicBool>) {
        let mut machines = lock(&self.machines);
        if machines
            .get(machine)
            .is_some_and(|(_, now)| Arc::ptr_eq(now, cancel))
        {
            machines.remove(machine);
        }
    }

    /// The machine is no longer paired.
    pub fn end_for(&self, machine: &str) {
        if let Some((_, cancel)) = lock(&self.machines).remove(machine) {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The machine says that a preview is over.
    fn end(&self, machine: &str, id: RequestId) {
        let mut machines = lock(&self.machines);
        if machines.get(machine).is_some_and(|(now, _)| *now == id)
            && let Some((_, cancel)) = machines.remove(machine)
        {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Ends what is drawn for every machine.
    pub fn end_all(&self) {
        for (_, (_, cancel)) in lock(&self.machines).drain() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

/// A name of its own for each program that runs, used again once it ended.
struct Slot {
    slots: Arc<Mutex<Vec<bool>>>,
    number: usize,
}

impl Slot {
    fn take(slots: &Arc<Mutex<Vec<bool>>>) -> Self {
        let mut taken = lock(slots);
        let number = taken.iter().position(|t| !t).unwrap_or(taken.len());
        if number == taken.len() {
            taken.push(true);
        } else {
            taken[number] = true;
        }
        Self {
            slots: slots.clone(),
            number,
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        lock(&self.slots)[self.number] = false;
    }
}

/// The preview program with one file open. Dropped, it ends.
struct Drawer {
    input: Box<dyn Write + Send>,
    process: Box<dyn Process>,
    told: Receiver<(Told, Vec<u8>)>,
    _slot: Slot,
}

impl Drop for Drawer {
    fn drop(&mut self) {
        self.process.kill();
    }
}

impl Drawer {
    fn open(shared: &Shared, file: &File, ending: &str) -> Result<Self, String> {
        let plugins = &shared.plugins;
        let slot = Slot::take(&shared.previews.slots);
        let name = format!("centersearch-preview-{}", slot.number);
        let program = &shared.preview_program;
        let start = plugins.data_dir.join(&name);
        let not_started = |why: String| {
            shared.log.error(format!("preview program: {why}"));
            format!("The preview program could not be started: {why}. Install CenterSearch again.")
        };
        fs::create_dir_all(&start).map_err(|e| not_started(e.to_string()))?;
        let Launched {
            input,
            mut output,
            mut process,
            errors,
            network_enforced,
            card_closed: _,
        } = launch(
            plugins.rights,
            &LaunchSpec {
                worker: false,
                card: Card::Unused,
                folder: &name,
                program,
                plugin_dir: program.parent().unwrap_or(Path::new(".")),
                data_dir: &start,
                network: NetworkAccess::None,
            },
        )
        .map_err(not_started)?;
        if !network_shut(plugins.rights, network_enforced) {
            process.kill();
            return Err(not_started("its network could not be shut".into()));
        }
        drop(errors);
        let (tell, told) = mpsc::channel();
        let mut drawer = Self {
            input,
            process,
            told,
            _slot: slot,
        };
        thread::Builder::new()
            .name("preview-output".into())
            .spawn(move || {
                while let Ok(told) = preview::read::<Told>(&mut output) {
                    if tell.send(told).is_err() {
                        break;
                    }
                }
            })
            .map_err(|e| not_started(e.to_string()))?;
        let number = drawer.process.hand(file).map_err(not_started)?;
        drawer.ask(&Ask::Open {
            source: Source::Handed(number),
            ending: ending.to_owned(),
        });
        Ok(drawer)
    }

    /// A program that has ended takes nothing: [`Drawer::next`] says why.
    fn ask(&mut self, ask: &Ask) {
        let _ = preview::write(&mut self.input, ask, &[]);
    }

    /// What it tells next; a reason of its own is the error.
    fn next(&self, wanted: &dyn Fn() -> bool) -> Result<(Told, Vec<u8>), String> {
        loop {
            if !wanted() {
                return Err(NOT_WANTED.into());
            }
            match self.told.recv_timeout(LOOK) {
                Ok((Told::Failed(why), _)) => return Err(why),
                Ok(told) => return Ok(told),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(STOPPED.into()),
            }
        }
    }
}

/// Pieces of text the search looks for, as they are compared.
fn terms_of(shared: &Shared, search: &SearchText) -> Vec<MarkTerm> {
    let query = Query {
        id: 0,
        text: search.text.clone(),
        filters: Vec::new(),
        shortcuts: search.shortcuts.clone(),
        sort: Sort {
            key: SortKey::Name,
            descending: false,
        },
        rows: RowRange { start: 0, end: 0 },
        include_offline: true,
    };
    requests::prepare(shared, &query)
        .ok()
        .and_then(|prepared| prepared.terms())
        .map(|terms: Terms| terms.pieces())
        .unwrap_or_default()
}

/// Where the text is that was looked for: the lines of an image, or the
/// parts of a document's text. A piece found in no line or part as a whole
/// is looked for by its words.
fn found_in_text(text: &str, boxes: &[Line], terms: &[MarkTerm]) -> FoundBy {
    let parts: Vec<&str> = if boxes.is_empty() {
        text.split("\n\n").collect()
    } else {
        boxes.iter().map(|b| b.text.as_str()).collect()
    };
    let holds = |part: &&str, term: &MarkTerm| !places(part, std::slice::from_ref(term)).is_empty();
    let mut kept: Vec<MarkTerm> = terms
        .iter()
        .flat_map(|term| {
            if parts.iter().any(|part| holds(part, term)) {
                vec![term.clone()]
            } else {
                words(std::slice::from_ref(term))
            }
        })
        .filter(|term| !term.text.is_empty() && term.text.len() <= MAX_SHORTCUT_TEXT)
        .collect();
    kept.truncate(MAX_MARK_TERMS);
    let hits = (0..parts.len()).filter(|i| kept.iter().any(|term| holds(&parts[*i], term)));
    let mut found = FoundBy::default();
    if boxes.is_empty() {
        found.parts = hits.take(MAX_PREVIEW_PAGES).map(|i| i as u32).collect();
        found.of = parts.len() as u32;
    } else {
        found.marks = hits
            .take(MAX_MARKS)
            .map(|i| Mark {
                x: boxes[i].x,
                y: boxes[i].y,
                width: boxes[i].width,
                height: boxes[i].height,
            })
            .collect();
    }
    found.terms = kept;
    found
}

/// The text stored of a file, or nothing; an error while it is locked.
fn stored(shared: &Shared, path: &str) -> media_db::Result<Option<TextRecord>> {
    let db = {
        let mut state = shared.images.state();
        shared.images.db(&mut state, shared)
    };
    let Some(db) = db else { return Ok(None) };
    match db.id_of(path)? {
        Some(id) => db.text(id),
        None => Ok(None),
    }
}

/// What the file was found by, from its stored text. Of a file without any,
/// such as another machine's, only the pieces are known.
fn found_by(shared: &Shared, path: &str, search: &SearchText) -> FoundBy {
    let terms = terms_of(shared, search);
    match stored(shared, path) {
        Err(_) => FoundBy::default(),
        _ if terms.is_empty() => FoundBy::default(),
        Ok(Some(record)) => found_in_text(&record.text, &record.boxes, &terms),
        Ok(None) => {
            let mut terms = terms;
            terms.retain(|term| term.text.len() <= MAX_SHORTCUT_TEXT);
            terms.truncate(MAX_MARK_TERMS);
            FoundBy {
                terms,
                ..FoundBy::default()
            }
        }
    }
}

/// A stored text over [`MAX_WHOLE_TEXT`] in parts of about this size, each
/// from one line to another.
const PART: usize = 32 * 1024;

fn parts_of(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut rest = text;
    while rest.len() > PART {
        let at = rest.floor_char_boundary(PART);
        let look = rest.floor_char_boundary(2 * PART);
        // One long line is cut between two letters.
        let (part, after) = match rest[at..look].find('\n') {
            Some(end) => (&rest[..at + end], &rest[at + end + 1..]),
            None => rest.split_at(at),
        };
        parts.push(part);
        rest = after;
    }
    parts.push(rest);
    parts
}

/// The stored text as it is shown: whole, or the part asked for.
fn shown(text: String, part: Option<u32>, terms: &[MarkTerm]) -> FileText {
    if part.is_none() && text.len() <= MAX_WHOLE_TEXT {
        return FileText::Whole(text);
    }
    let parts = parts_of(&text);
    let first = || {
        let first = parts.iter().position(|p| !places(p, terms).is_empty());
        first.unwrap_or(0)
    };
    let part = part.map_or_else(first, |part| part as usize);
    match parts.get(part) {
        Some(text) => FileText::Part {
            part: part as u32,
            parts: parts.len() as u32,
            text: (*text).to_owned(),
        },
        None => FileText::Problem(CHANGED.into()),
    }
}

/// The stored text of a document that can be opened; `None` for any other
/// file and for one without stored text.
fn text_of_document(
    shared: &Shared,
    path: &str,
    part: Option<u32>,
    search: Option<&SearchText>,
) -> Option<FileText> {
    let is_one = ending_of(path).is_some_and(|ending| is_document(&ending));
    if !is_one || shared.settings().settings.images.protection.is_empty() {
        return None;
    }
    let text = match stored(shared, path) {
        Ok(record) => record?.text,
        Err(media_db::Error::Locked) => return Some(FileText::Problem(TEXT_LOCKED.into())),
        Err(_) => return None,
    };
    if text.trim().is_empty() {
        return None;
    }
    if let Err(why) = open(shared, path) {
        return Some(FileText::Problem(why));
    }
    let terms = search.map(|search| terms_of(shared, search));
    Some(shown(text, part, &terms.unwrap_or_default()))
}

/// The root of the drive or folder worked on that an indexed file, or an
/// indexed folder, is in, when that is there.
pub(crate) fn root_of(shared: &Shared, path: &str, is_folder: bool) -> Option<String> {
    let name = name_of(path);
    let folder = path[..path.len() - name.len()].trim_end_matches(is_separator);
    let mut prefix = index_store::fold::fold(folder);
    prefix.push(std::path::MAIN_SEPARATOR as u8);
    let filter = |e: &EntryView| e.is_dir == is_folder && e.name == name && e.below(0);
    // Those of that name below the folder, some at a time.
    const ROWS: u32 = 4096;
    let mut start = 0;
    let row = loop {
        let found = shared.index.search(&SearchRequest {
            terms: Vec::new(),
            match_case: false,
            sort: index_store::SortKey::Name,
            descending: false,
            start,
            end: start.saturating_add(ROWS),
            volumes: requests::online(shared),
            filter: Some(&filter as &EntryFilter),
            path_filter: None,
            also: None,
            stop: None,
            folders: vec![prefix.clone()],
        });
        let got = found.rows.len();
        let here = |row: &index_store::Row| requests::path_of(&row.folder, &row.name) == path;
        if let Some(row) = found.rows.into_iter().find(here) {
            break row;
        }
        start = start.saturating_add(ROWS);
        if got < ROWS as usize || u64::from(start) >= found.total {
            return None;
        }
    };
    let volumes = shared.index.volumes();
    Some(volumes.into_iter().find(|v| v.id == row.volume)?.root)
}

/// Why an indexed file is not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NotOpened {
    /// One of CenterSearch's own files.
    Own,
    NotIndexed,
    Refused(Refused),
}

/// Opens an indexed file. CenterSearch's own files are given to nobody.
fn open_indexed(shared: &Shared, path: &str) -> Result<hand::Handed, NotOpened> {
    if own_files::of(shared).holds(Path::new(path)) {
        return Err(NotOpened::Own);
    }
    let root = root_of(shared, path, false).ok_or(NotOpened::NotIndexed)?;
    open_in(shared, path, root)
}

/// Opens a file in the drive or folder with the top folder `root`, unless it
/// is one of CenterSearch's own.
pub(crate) fn open_in(
    shared: &Shared,
    path: &str,
    root: String,
) -> Result<hand::Handed, NotOpened> {
    let own = own_files::of(shared);
    if own.holds(Path::new(path)) {
        return Err(NotOpened::Own);
    }
    let opened = hand::open_any_size(path, &[root]).map_err(NotOpened::Refused)?;
    // By another path, such as one with a drive letter of its own.
    match crate::sys::real_path(&opened.file) {
        Ok(real) if own.holds(&real) => Err(NotOpened::Own),
        Ok(_) => Ok(opened),
        Err(_) => Err(NotOpened::Refused(Refused::Fault)),
    }
}

fn open(shared: &Shared, path: &str) -> Result<hand::Handed, String> {
    open_indexed(shared, path).map_err(|why| {
        let why = match why {
            NotOpened::Own => OWN_FILE,
            NotOpened::NotIndexed => NOT_INDEXED,
            NotOpened::Refused(refused) => not_opened(refused),
        };
        why.to_owned()
    })
}

/// Why a file could not be opened, for the user.
fn not_opened(refused: Refused) -> &'static str {
    match refused {
        Refused::Link => "The file is reached through a link, which is not followed.",
        Refused::OnlineOnly => {
            "The file is only online, and a preview does not download it. Open the file to \
             download it."
        }
        Refused::Gone => "The file is no longer there.",
        Refused::NoAccess => "CenterSearch has no access to this file.",
        Refused::InUse => "The file is in use by another program. Close it there, then try again.",
        _ => NOT_OPENED,
    }
}

/// The ending of the file's name, in small letters.
fn ending_of(path: &str) -> Option<String> {
    let (stem, ending) = name_of(path).rsplit_once('.')?;
    (!stem.is_empty()).then(|| ending.to_lowercase())
}

/// An image, a PDF, a video or music, by its name.
fn is_drawn(path: &str) -> Result<(), String> {
    let known = image_extension(name_of(path)).is_some();
    let other = ending_of(path)
        .is_some_and(|ending| may_be_video(&ending) || is_music(&ending) || ending == PHOTOSHOP);
    if known || other {
        Ok(())
    } else {
        Err(NOT_DRAWN.to_owned())
    }
}

/// Reads a page of a PDF again, for the places of what was looked for.
fn read_page(
    shared: &Shared,
    path: &str,
    page: u32,
    search: &SearchText,
    wanted: &dyn Fn() -> bool,
) -> Result<Vec<Mark>, String> {
    is_drawn(path)?;
    let worker = images::reader(shared).ok_or(NO_OCR)?;
    let file = open(shared, path)?;
    let ending = image_extension(name_of(path)).unwrap_or("");
    let mut drawer = Drawer::open(shared, &file.file, ending)?;
    drop(file);
    drawer.ask(&Ask::ForReading { page });
    let bmp = loop {
        if let (Told::Picture { .. }, bytes) = drawer.next(wanted)? {
            break bytes;
        }
    };
    drop(drawer);
    // Handed over in memory: it lies in no file.
    let (from, mut to) = std::io::pipe().map_err(|_| NOT_READ)?;
    let from = as_file(from);
    let plugins = &shared.plugins;
    let run = plugins.worker_run(&worker).ok_or(NO_OCR)?;
    let (id, answer) = plugins
        .hand_for_answer(&worker, run, &from, |id, file| WorkerTask::Ocr {
            id,
            image: 0,
            file,
            extension: "bmp".into(),
        })
        .map_err(|_| NOT_READ)?;
    drop(from);
    let _ = thread::Builder::new()
        .name("preview-page".into())
        .spawn(move || to.write_all(&bmp));
    let done = loop {
        match answer.recv_timeout(LOOK) {
            Ok(done) => break Ok(done),
            Err(RecvTimeoutError::Disconnected) => break Err(NOT_READ),
            Err(RecvTimeoutError::Timeout) if !wanted() => break Err(NOT_WANTED),
            Err(RecvTimeoutError::Timeout) if plugins.worker_run(&worker) != Some(run) => {
                break Err(NOT_READ);
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    };
    plugins.forget_answer(&worker, id);
    match done? {
        WorkerToService::TextRead(read) if !read.boxes.is_empty() => {
            let lines: Vec<Line> = read.boxes.iter().cloned().map(Line::from).collect();
            Ok(found_in_text(&read.text, &lines, &terms_of(shared, search)).marks)
        }
        WorkerToService::TextRead(_) => Ok(Vec::new()),
        _ => Err(NOT_READ.into()),
    }
}

#[cfg(windows)]
fn as_file(pipe: std::io::PipeReader) -> File {
    std::os::windows::io::OwnedHandle::from(pipe).into()
}

#[cfg(not(windows))]
fn as_file(pipe: std::io::PipeReader) -> File {
    std::os::fd::OwnedFd::from(pipe).into()
}

/// Draws a page or an image for a paired machine.
fn draw(
    shared: &Shared,
    view: &PreviewView,
    with_text: bool,
    wanted: &dyn Fn() -> bool,
) -> Result<PreviewPicture, String> {
    is_drawn(&view.path)?;
    let file = open(shared, &view.path)?;
    let ending = ending_of(&view.path).unwrap_or_default();
    let mut drawer = Drawer::open(shared, &file.file, &ending)?;
    drop(file);
    let by = match &view.search {
        Some(search) if with_text => found_by(shared, &view.path, search),
        _ => FoundBy::default(),
    };
    // The pages with a match are named once, with the first drawing.
    let look = view.page.is_none() && !by.terms.is_empty();
    drawer.ask(&Ask::Find {
        terms: by.terms,
        parts: by.parts,
        of: by.of,
        pages: look,
    });
    drawer.ask(&Ask::Show {
        page: view.page.map_or(Page::FirstMatch, Page::Number),
        width: view.width,
        height: view.height,
        as_jpeg: true,
    });
    let mut drawn = PreviewPicture::default();
    let mut looking = look;
    while looking || drawn.picture.is_empty() {
        match drawer.next(wanted)? {
            // An image is not looked through.
            (Told::Opened { pages }, _) => {
                drawn.pages = pages;
                looking &= pages > 0;
            }
            (Told::Video { facts, .. }, _) => {
                drawn.video = Some(facts);
                looking = false;
            }
            (Told::Music { facts, cover }, _) => {
                drawn.music = Some(Box::new(facts));
                looking = false;
                if !cover {
                    break;
                }
            }
            (Told::Found { found, scans, done }, _) => {
                (drawn.found, drawn.scans) = (found, scans);
                looking = !done;
            }
            (Told::Picture { page, marks, .. }, bytes) => {
                drawn.page = page;
                drawn.picture = bytes;
                drawn.marks = marks;
            }
            (Told::Failed(why), _) => return Err(why),
            _ => return Err(NOT_OPENED.into()),
        }
    }
    if drawn.pages == 0 {
        drawn.marks = by.marks;
    }
    Ok(drawn)
}

/// Reads a text file, or a part of it, for a paired machine.
fn read_text(
    shared: &Shared,
    path: &str,
    part: Option<u32>,
    search: Option<&SearchText>,
    wanted: &dyn Fn() -> bool,
) -> Result<FileText, String> {
    // One that may be either is looked at.
    let either = ending_of(path).is_some_and(|ending| ending == VIDEO_OR_TEXT);
    if is_drawn(path).is_ok() && !either {
        return Ok(FileText::NotText);
    }
    let file = open(shared, path)?;
    let mut drawer = Drawer::open(shared, &file.file, "")?;
    drop(file);
    let terms = search.filter(|_| part.is_none());
    let terms = terms.map_or_else(Vec::new, |search| terms_of(shared, search));
    if !terms.is_empty() {
        drawer.ask(&Ask::Find {
            terms,
            parts: Vec::new(),
            of: 0,
            pages: true,
        });
    }
    drawer.ask(&part.map_or(Ask::WholeText, |part| Ask::Text { part }));
    let text = |bytes| String::from_utf8(bytes).map_err(|_| NOT_OPENED.to_owned());
    let (mut of, mut first) = (0, 0);
    loop {
        match drawer.next(wanted)? {
            (Told::Text { parts, .. }, _) if part.is_some_and(|part| part >= parts) => {
                return Err(CHANGED.into());
            }
            (Told::Text { parts, .. }, _) => of = parts,
            (Told::NotText, _) => return Ok(FileText::NotText),
            (Told::Found { found, .. }, _) => first = found.first().copied().unwrap_or(0),
            // Of a large file: the part with the match is asked for.
            (Told::TextPart { part: 0 }, _) if part.is_none() && first > 0 => {
                drawer.ask(&Ask::Text { part: first });
            }
            (Told::WholeText, bytes) => return text(bytes).map(FileText::Whole),
            (Told::TextPart { part }, bytes) if part < of && bytes.len() <= MAX_TEXT_PART => {
                let text = text(bytes)?;
                return Ok(FileText::Part {
                    part,
                    parts: of,
                    text,
                });
            }
            _ => return Err(NOT_OPENED.into()),
        }
    }
}

/// Answers a paired machine's request about a preview. The text a file was
/// found by is marked only for a machine that gave the password or key file.
pub(crate) fn answer_peer(
    shared: &Shared,
    caller: &Caller,
    req: &PeerRequest,
) -> Option<PeerReply> {
    let machine = caller.name.as_str();
    let previews = &shared.previews;
    let with_text = shared.peers.gives_text(&caller.key);
    match req {
        PeerRequest::Preview { id, view } => {
            let cancel = previews.begin(machine, *id);
            let since = Instant::now();
            let wanted = || still(shared, &cancel) && since.elapsed() < PEER_LIMIT;
            let preview = draw(shared, view, with_text, &wanted).unwrap_or_else(not_drawn);
            previews.answered(machine, &cancel);
            Some(PeerReply::Preview { id: *id, preview })
        }
        PeerRequest::PreviewPage {
            id,
            path,
            page,
            search,
        } => {
            let cancel = previews.begin(machine, *id);
            let since = Instant::now();
            let wanted = || still(shared, &cancel) && since.elapsed() < PEER_LIMIT;
            let page = if with_text {
                marks_or_why(read_page(shared, path, *page, search, &wanted))
            } else {
                PageMarks::default()
            };
            previews.answered(machine, &cancel);
            Some(PeerReply::Marks { id: *id, page })
        }
        PeerRequest::ReadText {
            id,
            path,
            part,
            search,
        } => {
            let cancel = previews.begin(machine, *id);
            let since = Instant::now();
            let wanted = || still(shared, &cancel) && since.elapsed() < PEER_LIMIT;
            let search = search.as_ref();
            let of_document = with_text
                .then(|| text_of_document(shared, path, *part, search))
                .flatten();
            let text = of_document.unwrap_or_else(|| {
                // The bytes of an RTF file read as text and hold its own.
                if !with_text && ending_of(path).is_some_and(|ending| is_document(&ending)) {
                    return FileText::NotText;
                }
                let read = read_text(shared, path, *part, search, &wanted);
                read.unwrap_or_else(FileText::Problem)
            });
            previews.answered(machine, &cancel);
            Some(PeerReply::Text { id: *id, text })
        }
        PeerRequest::StopPreview { id } => {
            previews.end(machine, *id);
            Some(PeerReply::Stopped { id: *id })
        }
        PeerRequest::Search { .. } | PeerRequest::TextKey { .. } | PeerRequest::File { .. } => None,
    }
}

fn still(shared: &Shared, cancel: &AtomicBool) -> bool {
    !cancel.load(Ordering::Relaxed) && !shared.stopping.load(Ordering::Relaxed)
}

fn not_drawn(problem: String) -> PreviewPicture {
    PreviewPicture {
        problem,
        ..PreviewPicture::default()
    }
}

fn marks_or_why(read: Result<Vec<Mark>, String>) -> PageMarks {
    match read {
        Ok(marks) => PageMarks {
            problem: String::new(),
            marks,
        },
        Err(problem) => PageMarks {
            problem,
            marks: Vec::new(),
        },
    }
}

/// Asks a paired machine and waits for its answer; when that is no longer
/// wanted, the machine is told.
fn ask_machine(
    shared: &Arc<Shared>,
    machine: &str,
    id: RequestId,
    req: &PeerRequest,
    cancel: &AtomicBool,
) -> Result<PeerReply, String> {
    let job = |req| match shared.peers.with_node(|n| n.ask_job(machine, req)) {
        None => Err(peers::OFF),
        Some(None) => Err(peers::NOT_THERE),
        Some(Some(job)) => Ok(job),
    };
    let asked = job(req)?;
    let (send, answer) = mpsc::channel();
    // It holds a connection only until the machine answers.
    thread::Builder::new()
        .name("preview-ask".into())
        .spawn(move || {
            let _ = send.send(asked.run(PEER_LIMIT));
        })
        .map_err(|_| peers::NO_ANSWER)?;
    loop {
        match answer.recv_timeout(LOOK) {
            Ok(Some(reply)) => return Ok(reply),
            Ok(None) | Err(RecvTimeoutError::Disconnected) => return Err(peers::NO_ANSWER.into()),
            Err(RecvTimeoutError::Timeout) if still(shared, cancel) => {}
            Err(RecvTimeoutError::Timeout) => {
                if let Ok(stop) = job(&PeerRequest::StopPreview { id }) {
                    stop.run(STOP_LIMIT);
                }
                return Err(NOT_WANTED.into());
            }
        }
    }
}

/// What a window waits for about its preview: one thing at a time.
pub(crate) struct Waiting {
    id: RequestId,
    cancel: Arc<AtomicBool>,
    reply: Receiver<ServiceReply>,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Waiting {
    pub fn is(&self, id: RequestId) -> bool {
        self.id == id
    }

    /// The answer once it is there; `Err` when none comes.
    pub fn poll(&self) -> Result<Option<ServiceReply>, ()> {
        match self.reply.try_recv() {
            Ok(reply) => Ok(Some(reply)),
            Err(mpsc::TryRecvError::Empty) => Ok(None),
            Err(mpsc::TryRecvError::Disconnected) => Err(()),
        }
    }

    /// Begins to answer a request about a preview, on a thread of its own
    /// which `threads` keeps; `None` for any other request.
    pub fn start(
        shared: &Arc<Shared>,
        req: TrayRequest,
        threads: &mut Vec<thread::JoinHandle<()>>,
    ) -> Option<Self> {
        let (TrayRequest::PreviewText { id, .. }
        | TrayRequest::PreviewPage { id, .. }
        | TrayRequest::PreviewFrom { id, .. }
        | TrayRequest::ReadText { id, .. }) = req
        else {
            return None;
        };
        threads.retain(|t| !t.is_finished());
        let cancel = Arc::new(AtomicBool::new(false));
        let (send, reply) = mpsc::channel();
        let (shared, stop) = (Arc::clone(shared), Arc::clone(&cancel));
        let thread = thread::Builder::new()
            .name("preview".into())
            .spawn(move || {
                if let Some(reply) = answer(&shared, req, &stop) {
                    let _ = send.send(reply);
                }
            })
            .ok()?;
        threads.push(thread);
        Some(Self { id, cancel, reply })
    }
}

fn answer(shared: &Arc<Shared>, req: TrayRequest, cancel: &AtomicBool) -> Option<ServiceReply> {
    let number = || shared.previews.next.fetch_add(1, Ordering::Relaxed);
    Some(match req {
        TrayRequest::PreviewText { id, path, search } => ServiceReply::PreviewText {
            id,
            found: found_by(shared, &path, &search),
        },
        TrayRequest::PreviewPage {
            id,
            machine,
            path,
            page,
            search,
        } if machine.is_empty() => {
            let wanted = || still(shared, cancel);
            let read = read_page(shared, &path, page, &search, &wanted);
            ServiceReply::PreviewMarks {
                id,
                page: marks_or_why(read),
            }
        }
        TrayRequest::PreviewPage {
            id,
            machine,
            path,
            page,
            search,
        } => {
            let theirs = number();
            let req = PeerRequest::PreviewPage {
                id: theirs,
                path,
                page,
                search,
            };
            let page = match ask_machine(shared, &machine, theirs, &req, cancel) {
                Ok(PeerReply::Marks { page, .. }) => page,
                Ok(_) => marks_or_why(Err(peers::NO_ANSWER.into())),
                Err(why) => marks_or_why(Err(why)),
            };
            ServiceReply::PreviewMarks { id, page }
        }
        TrayRequest::PreviewFrom { id, machine, view } => {
            let theirs = number();
            let req = PeerRequest::Preview { id: theirs, view };
            let preview = match ask_machine(shared, &machine, theirs, &req, cancel) {
                Ok(PeerReply::Preview { preview, .. }) => preview,
                Ok(_) => not_drawn(peers::NO_ANSWER.into()),
                Err(why) => not_drawn(why),
            };
            ServiceReply::Preview { id, preview }
        }
        TrayRequest::ReadText {
            id,
            machine,
            path,
            part,
            search,
        } if machine.is_empty() => {
            let text = text_of_document(shared, &path, part, search.as_ref());
            ServiceReply::Text {
                id,
                text: text.unwrap_or(FileText::NotText),
            }
        }
        TrayRequest::ReadText {
            id,
            machine,
            path,
            part,
            search,
        } => {
            let theirs = number();
            let req = PeerRequest::ReadText {
                id: theirs,
                path,
                part,
                search,
            };
            let text = match ask_machine(shared, &machine, theirs, &req, cancel) {
                Ok(PeerReply::Text { text, .. }) => text,
                Ok(_) => FileText::Problem(peers::NO_ANSWER.into()),
                Err(why) => FileText::Problem(why),
            };
            ServiceReply::Text { id, text }
        }
        _ => return None,
    })
}

/// The preview program beside the service's.
pub(crate) fn beside_the_program() -> PathBuf {
    preview::place(&std::env::current_exe().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(text: &str) -> MarkTerm {
        MarkTerm {
            text: text.into(),
            case: false,
            accents: false,
        }
    }

    #[test]
    fn a_large_stored_text_is_cut_between_lines_and_begins_at_its_match() {
        let line = "re\u{e7}u of many\n";
        let mut text = line.repeat(MAX_WHOLE_TEXT / line.len());
        assert_eq!(
            shown(text.clone(), None, &[]),
            FileText::Whole(text.clone())
        );
        text += &"\u{e7}".repeat(100_000);
        text += "\nthe Invoice\n";
        let parts = parts_of(&text);
        assert!(parts.iter().all(|part| part.len() <= MAX_TEXT_PART));
        assert!(parts[..100].iter().all(|part| part.ends_with("many")));
        let long = parts.concat().matches('\u{e7}').count();
        assert_eq!(long, text.matches('\u{e7}').count(), "nothing is lost");
        let first = |term: &str| match shown(text.clone(), None, &[self::term(term)]) {
            FileText::Part {
                part, parts, text, ..
            } => (parts - part, text),
            other => panic!("{other:?}"),
        };
        let (left, last) = first("invoice");
        assert!(left == 1 && last.contains("Invoice"));
        assert_eq!(first("nowhere").0 as usize, parts.len());
        let after = shown(text.clone(), Some(parts.len() as u32), &[]);
        assert_eq!(after, FileText::Problem(CHANGED.into()));
    }

    #[test]
    fn why_a_file_is_not_opened_is_told() {
        assert!(not_opened(Refused::Gone).contains("no longer there"));
        assert!(not_opened(Refused::NoAccess).contains("no access"));
        assert!(not_opened(Refused::InUse).contains("in use by another program"));
        assert_eq!(not_opened(Refused::Fault), NOT_OPENED);
    }

    fn line(y: f32, text: &str) -> Line {
        Line {
            x: 0.1,
            y,
            width: 0.5,
            height: 0.05,
            text: text.into(),
        }
    }

    #[test]
    fn the_lines_of_an_image_that_hold_a_piece_are_marked() {
        let lines = [
            line(0.1, "Reçu no. 77"),
            line(0.2, "nothing here"),
            line(0.3, "recu 78"),
        ];
        let found = found_in_text("", &lines, &[term("recu")]);
        let at: Vec<f32> = found.marks.iter().map(|m| m.y).collect();
        assert_eq!(at, [0.1, 0.3]);
        assert!(found.parts.is_empty());
    }

    #[test]
    fn a_phrase_that_runs_over_two_lines_is_marked_by_its_words() {
        let lines = [
            line(0.1, "Invoice"),
            line(0.2, "2048 of May"),
            line(0.3, "x"),
        ];
        let found = found_in_text("", &lines, &[term("invoice 2048")]);
        assert_eq!(found.marks.len(), 2);
        assert_eq!(found.terms, [term("invoice"), term("2048")]);
        // One that is whole in a line is not cut up.
        let whole = [line(0.1, "Invoice 2048"), line(0.2, "invoice 9")];
        assert_eq!(
            found_in_text("", &whole, &[term("invoice 2048")])
                .marks
                .len(),
            1
        );
    }

    #[test]
    fn a_documents_parts_with_a_match_are_named() {
        let text = "first page\n\nInvoice\n2048\n\nthird\n\ninvoice 2048";
        let found = found_in_text(text, &[], &[term("invoice 2048")]);
        assert_eq!((found.parts, found.of), (vec![1, 3], 4));
        assert!(found.marks.is_empty());
    }

    #[test]
    fn a_machines_new_preview_ends_the_one_before() {
        let previews = Previews::default();
        let first = previews.begin("laptop", 1);
        let other = previews.begin("nas", 1);
        let second = previews.begin("laptop", 2);
        assert!(first.load(Ordering::Relaxed));
        // Told late that the first is over, the second goes on.
        previews.end("laptop", 1);
        assert!(!second.load(Ordering::Relaxed));
        previews.end("laptop", 2);
        assert!(second.load(Ordering::Relaxed) && !other.load(Ordering::Relaxed));
        previews.end_all();
        assert!(other.load(Ordering::Relaxed));
    }

    #[test]
    fn a_machine_that_started_again_keeps_its_new_preview_of_the_same_number() {
        let previews = Previews::default();
        let before = previews.begin("laptop", 0);
        let new = previews.begin("laptop", 0);
        previews.answered("laptop", &before);
        assert!(!new.load(Ordering::Relaxed));
        previews.end_for("laptop");
        assert!(new.load(Ordering::Relaxed));
    }

    #[test]
    fn each_running_program_has_a_name_of_its_own() {
        let slots = Arc::default();
        let (a, b) = (Slot::take(&slots), Slot::take(&slots));
        assert_eq!((a.number, b.number), (0, 1));
        drop(a);
        assert_eq!(Slot::take(&slots).number, 0);
    }
}
