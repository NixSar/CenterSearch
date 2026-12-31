//! Which image is worked on next, and what happens to an answer.
//!
//! Each worker has one file at a time, for as long as it takes. Work that
//! fails, or whose worker crashes on it, is tried once more and then stays
//! failed. A file on which a worker stood still goes behind the others; the
//! third time it is failed. An image whose worker was ended by the service,
//! or could go no further itself, waits.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use core_protocol::health::{FlagChange, HealthConfig, WorkerHealth};
use core_protocol::images::WorkKind;
use core_protocol::message::{CategoryScore, ImageId, RequestId, TextBox};
use media_db::{Image, Line, MediaDb, Pass, PassEnd, TagRecord, Task, TextRecord, WorkState};

/// The kinds of work a worker can be given.
pub const KINDS: [WorkKind; 3] = [WorkKind::Ocr, WorkKind::Tag, WorkKind::Text];
/// Tries an image gets before it stays failed.
const TRIES: u32 = 2;
/// Times a worker may stand still on a file before the file is failed.
const HANGS: u32 = 3;
const HUNG: &str = "The plugin stood still on this file three times.";
/// Images refused in one step, at most, so a step stays short.
const REFUSED_PER_STEP: usize = 64;
/// Images that cannot be opened for now, in one step, at most.
const WAITS_PER_STEP: usize = 64;
const STOPPED: &str = "The worker stopped while it worked on the image.";
const STILL: &str = "The plugin stood still on this file.";
const NO_ACCESS: &str = "The system does not let it be opened.";

/// The time of a document larger than this says nothing of the worker's
/// usual speed, as that of a PDF.
const LARGE: u64 = 16 * 1024 * 1024;

fn is_pdf(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("pdf"))
}

pub fn task_of(kind: WorkKind) -> Task {
    match kind {
        WorkKind::Ocr => Task::Ocr,
        WorkKind::Tag => Task::Tag,
        WorkKind::Faces => Task::Faces,
        WorkKind::Text => Task::Text,
    }
}

fn slot_of(kind: WorkKind) -> Option<usize> {
    KINDS.iter().position(|k| *k == kind)
}

/// The worker's plugin folder and its model picked for a kind of work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// The model's file, or another name for what does the work: work done
    /// under another name is done again.
    pub model: String,
    /// The model is a file the worker loads first.
    pub loads: bool,
    pub worker: String,
}

/// What came of handing an image to a worker.
pub enum Sent {
    /// It is out; the answer carries this number.
    Id(RequestId),
    /// The worker takes nothing now.
    NotNow,
    /// The image may not be handed over; a try is counted.
    Refused(String),
    /// The image cannot be opened for now; it waits for the next pass.
    Wait,
    /// It is not there: it is not known any more until the index has it.
    Gone,
    /// The system does not let it be opened: it is left until the user has
    /// it tried again.
    NoAccess,
    /// It is not on the disk: it is left until it is.
    OnlineOnly,
}

/// A file counted as only online.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Online {
    pub kind: WorkKind,
    pub image: ImageId,
    pub path: String,
}

/// How a run of a worker ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    Crashed,
    /// It stood still, and was ended for it.
    Hung,
    /// As the service or the user wanted.
    ByService,
}

/// The workers, as the queue needs them.
pub trait Workers {
    /// The number of a worker's current run; `None` while it does not run.
    fn run(&self, worker: &str) -> Option<u64>;
    /// How this run of a worker ended.
    fn end(&self, worker: &str, run: u64) -> End;
    /// Asks this run of a worker to load a model file.
    fn load(&mut self, worker: &str, run: u64, kind: WorkKind, model: &str) -> Option<RequestId>;
    /// Opens an image and hands it to this run of a worker, and to no other.
    fn work(&mut self, worker: &str, run: u64, kind: WorkKind, image: ImageId, path: &str) -> Sent;
}

/// A worker's answer.
pub enum Answer {
    ModelLoaded,
    ModelRefused(String),
    Text {
        text: String,
        /// The file has more text than this.
        cut: bool,
        boxes: Vec<TextBox>,
    },
    Tags {
        categories: Vec<CategoryScore>,
        description: String,
    },
    Failed(String),
    /// The worker itself can go no further; the image is not at fault.
    GivenBack,
}

/// What the user is told of. Speeds are images per minute.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A try at a file came to nothing: it was not opened, the worker could
    /// not read it, or the worker stopped or stood still on it.
    NotRead {
        worker: String,
        path: String,
        reason: String,
    },
    Slow {
        worker: String,
        now_per_min: f32,
        normal_per_min: Option<f32>,
    },
    Recovered {
        worker: String,
    },
}

enum Model {
    None,
    Loading(Loaded, RequestId),
    Loaded(Loaded),
    Refused(Loaded, String),
}

#[derive(Clone, PartialEq, Eq)]
struct Loaded {
    worker: String,
    run: u64,
    model: String,
}

impl Model {
    fn is_for(&self, wanted: &Loaded) -> bool {
        match self {
            Model::None => false,
            Model::Loading(l, _) | Model::Loaded(l) | Model::Refused(l, _) => l == wanted,
        }
    }
}

struct Slot {
    pick: Option<Pick>,
    model: Model,
    finished: VecDeque<Instant>,
}

struct Job {
    id: RequestId,
    image: ImageId,
    kind: WorkKind,
    /// Size and time of the file when it was handed out.
    file: (u64, i64),
    worker: String,
    run: u64,
    model: String,
    started: Instant,
    /// Its time says nothing of the worker's speed: a PDF, or work begun
    /// under other settings.
    apart: bool,
}

/// The files a look at the index found.
#[derive(Default)]
pub struct Found {
    /// For OCR and tags.
    pub images: Vec<Image>,
    /// Read as documents.
    pub documents: Vec<Image>,
    /// Paths of files that were changed just now: they are read once they
    /// stay as they are.
    pub changing: Vec<String>,
}

/// Compares these files with what the store has; [`Queue::store`] stores
/// what is found. Needs no queue, so none is held meanwhile. With `places`,
/// the drives and folders of the index, what is in none of them is gone too.
/// `left` is what [`Queue::left_out`] says.
pub fn compare<'a>(
    db: &'a MediaDb,
    found: &Found,
    places: Option<Vec<String>>,
    left: Vec<Task>,
) -> media_db::Result<Pass<'a>> {
    let mut pass = db.pass();
    if let Some(places) = places {
        pass.only_in(places);
    }
    for task in left {
        pass.leave(task);
    }
    for path in &found.changing {
        pass.wait(path)?;
    }
    let images = found.images.iter().map(|image| (image, false));
    let documents = found.documents.iter().map(|image| (image, true));
    for (image, document) in images.chain(documents) {
        let seen = match document {
            true => pass.see_document(image),
            false => pass.see(image),
        };
        match seen {
            // A path over the limit: only this file is left out.
            Ok(()) | Err(media_db::Error::Refused(_)) => {}
            Err(e) => return Err(e),
        }
    }
    Ok(pass)
}

/// The files counted as only online.
pub fn online_only(db: &MediaDb) -> Vec<Online> {
    let mut out = Vec::new();
    for kind in KINDS {
        let ids = db.in_state(task_of(kind), WorkState::OnlineOnly);
        for image in ids.unwrap_or_default() {
            if let Ok(Some(found)) = db.image(image) {
                let path = found.path;
                out.push(Online { kind, image, path });
            }
        }
    }
    out
}

pub struct Queue {
    db: Arc<MediaDb>,
    config: HealthConfig,
    slots: [Slot; KINDS.len()],
    /// The file that is out for each kind of work.
    jobs: [Option<Job>; KINDS.len()],
    /// Files a worker stood still on, and how many times: they go behind
    /// the others, in this order.
    hung: Vec<(ImageId, WorkKind, u32)>,
    health: HashMap<String, WorkerHealth>,
    /// Images that wait for the next pass: they cannot be opened for now,
    /// or were given back.
    held: HashSet<ImageId>,
    /// Images a worker gave back once: a second time counts as a try.
    given_back: HashSet<ImageId>,
    /// For each kind of work, where a step that met its share of such
    /// images goes on.
    resume: [Option<ImageId>; KINDS.len()],
    /// For each kind of work, nothing is left but images that are held:
    /// the store is not searched until something waits again.
    drained: [bool; KINDS.len()],
    events: Vec<Event>,
    /// Why the store takes nothing: no work goes on with this queue.
    problem: Option<String>,
}

impl Queue {
    pub fn new(db: Arc<MediaDb>, config: HealthConfig) -> Self {
        let slot = || Slot {
            pick: None,
            model: Model::None,
            finished: VecDeque::new(),
        };
        Self {
            db,
            config,
            slots: [(); KINDS.len()].map(|()| slot()),
            jobs: Default::default(),
            hung: Vec::new(),
            health: HashMap::new(),
            held: HashSet::new(),
            given_back: HashSet::new(),
            resume: [None; KINDS.len()],
            drained: [false; KINDS.len()],
            events: Vec::new(),
            problem: None,
        }
    }

    /// The files that no worker is picked for: a pass leaves them as they
    /// are.
    pub fn left_out(&self) -> Vec<Task> {
        let picked = |kind| self.pick(kind).is_some();
        let mut left = Vec::new();
        if !picked(WorkKind::Ocr) && !picked(WorkKind::Tag) {
            left.push(Task::Ocr);
        }
        if !picked(WorkKind::Text) {
            left.push(Task::Text);
        }
        left
    }

    /// Stores what [`compare`] found in the folders worked on. Files that
    /// could not be opened are tried again.
    pub fn store(&mut self, pass: Pass, folders: &[String]) -> media_db::Result<PassEnd> {
        self.held.clear();
        self.search_again();
        pass.finish(Some(folders))
    }

    /// Why the store took nothing, as on a full disk. The queue is at its
    /// end then: the store has to be opened again.
    pub fn problem(&self) -> Option<&str> {
        self.problem.as_deref()
    }

    fn note(&mut self, e: &media_db::Error) {
        if e.is_store() {
            self.problem = Some(e.to_string());
        }
    }

    /// Sets the model and worker for a kind of work. Images another model
    /// worked on wait again.
    pub fn set_pick(&mut self, kind: WorkKind, pick: Option<Pick>) {
        let Some(i) = slot_of(kind) else {
            return;
        };
        if self.slots[i].pick == pick {
            return;
        }
        if let Some(pick) = &pick {
            let _ = self.db.requeue_other(task_of(kind), &pick.model);
        }
        self.slots[i].pick = pick;
        self.slots[i].model = Model::None;
        self.search_again();
    }

    pub fn pick(&self, kind: WorkKind) -> Option<&Pick> {
        self.slots[slot_of(kind)?].pick.as_ref()
    }

    /// A file is out with a worker.
    pub fn working(&self) -> bool {
        self.jobs.iter().any(Option::is_some)
    }

    /// Nothing of this kind can be worked on before the next pass: what
    /// still waits is held.
    pub fn at_rest(&self, kind: WorkKind) -> bool {
        slot_of(kind).is_some_and(|i| self.drained[i] && self.jobs[i].is_none())
    }

    /// Whether a file is out with this worker.
    fn busy(&self, worker: &str) -> bool {
        self.jobs.iter().flatten().any(|job| job.worker == worker)
    }

    /// Forgets the files that are out; their answers are not stored. Tells
    /// of those whose worker crashed or stood still on them; `end` says how
    /// a run of a worker ended.
    pub fn halt(&mut self, end: impl Fn(&str, u64) -> End) -> Vec<Event> {
        for job in std::mem::take(&mut self.jobs).into_iter().flatten() {
            match end(&job.worker, job.run) {
                End::Crashed => self.not_read(&job.worker, job.image, STOPPED),
                End::Hung => self.not_read(&job.worker, job.image, STILL),
                End::ByService => {}
            }
        }
        std::mem::take(&mut self.events)
    }

    fn not_read(&mut self, worker: &str, image: ImageId, reason: &str) {
        // One that is not known any more has no path.
        if let Ok(Some(found)) = self.db.image(image) {
            self.events.push(Event::NotRead {
                worker: worker.to_owned(),
                path: found.path,
                reason: reason.to_owned(),
            });
        }
    }

    /// A worker's settings changed: its usual time is measured anew.
    pub fn forget_speed(&mut self, worker: &str) {
        let Some(health) = self.health.get_mut(worker) else {
            return;
        };
        let was_slow = health.is_flagged();
        health.reset();
        if was_slow {
            self.events.push(Event::Recovered {
                worker: worker.to_owned(),
            });
        }
        for job in self.jobs.iter_mut().flatten() {
            job.apart |= job.worker == worker;
        }
    }

    pub fn is_slow(&self, worker: &str) -> bool {
        self.health.get(worker).is_some_and(|h| h.is_flagged())
    }

    /// Why the picked model is not loaded, as the worker said.
    pub fn model_refused(&self, kind: WorkKind) -> Option<&str> {
        match &self.slots[slot_of(kind)?].model {
            Model::Refused(_, reason) => Some(reason),
            _ => None,
        }
    }

    /// Images of a kind of work done in the last minute.
    pub fn per_minute(&mut self, kind: WorkKind, now: Instant) -> f32 {
        let Some(i) = slot_of(kind) else {
            return 0.0;
        };
        let finished = &mut self.slots[i].finished;
        while finished
            .front()
            .is_some_and(|at| now.saturating_duration_since(*at) > Duration::from_secs(60))
        {
            finished.pop_front();
        }
        finished.len() as f32
    }

    /// These files are on the disk now: they wait again.
    pub fn on_disk(&mut self, files: &[Online]) {
        for file in files {
            let task = task_of(file.kind);
            // The store may have changed since they were asked for.
            let same = matches!(self.db.image(file.image), Ok(Some(i)) if i.path == file.path);
            let work = self.db.work(file.image, task).ok().flatten();
            if same && work.is_some_and(|w| w.state == WorkState::OnlineOnly) {
                let _ = self.db.waiting(file.image, task);
                self.search_again();
            }
        }
    }

    /// Images that failed, were skipped or had no access wait again.
    pub fn retry(&mut self) {
        self.hung.clear();
        self.given_back.clear();
        self.search_again();
        for kind in KINDS {
            let _ = self.db.retry(task_of(kind));
        }
    }

    /// Looks around: sees which workers ended, loads models, and hands the
    /// next image over.
    pub fn step(&mut self, now: Instant, workers: &mut dyn Workers) -> Vec<Event> {
        // A locked store ends the step; the next one tries again.
        if self.problem.is_none()
            && let Err(e) = self.advance(now, workers)
        {
            self.note(&e);
        }
        std::mem::take(&mut self.events)
    }

    fn advance(&mut self, now: Instant, workers: &mut dyn Workers) -> media_db::Result<()> {
        for i in 0..KINDS.len() {
            let Some(job) = self.jobs[i].take() else {
                continue;
            };
            if workers.run(&job.worker) == Some(job.run) {
                self.jobs[i] = Some(job);
                continue;
            }
            match workers.end(&job.worker, job.run) {
                End::Crashed => self.fail_try(&job.worker, job.image, job.kind, STOPPED)?,
                End::Hung => {
                    self.not_read(&job.worker, job.image, STILL);
                    self.hung_on(job.image, job.kind)?;
                }
                End::ByService => self.search_again(),
            }
        }
        for (i, kind) in KINDS.into_iter().enumerate() {
            let Some(pick) = self.slots[i].pick.clone() else {
                self.slots[i].model = Model::None;
                continue;
            };
            let busy = self.busy(&pick.worker);
            let slot = &mut self.slots[i];
            let Some(run) = workers.run(&pick.worker) else {
                slot.model = Model::None;
                continue;
            };
            let wanted = Loaded {
                worker: pick.worker.clone(),
                run,
                model: pick.model.clone(),
            };
            if slot.model.is_for(&wanted) || busy {
                continue;
            }
            if !pick.loads {
                slot.model = Model::Loaded(wanted);
                continue;
            }
            slot.model = match workers.load(&pick.worker, run, kind, &pick.model) {
                Some(id) => Model::Loading(wanted, id),
                None => Model::None,
            };
        }
        'kinds: for (i, kind) in KINDS.into_iter().enumerate() {
            let mut refused = 0;
            let mut waits = 0;
            let Model::Loaded(loaded) = &self.slots[i].model else {
                continue;
            };
            let loaded = loaded.clone();
            if self.drained[i] || self.busy(&loaded.worker) {
                continue;
            }
            let task = task_of(kind);
            let from_start = self.resume[i].is_none();
            let mut after = self.resume[i].take();
            let mut waits_again = false;
            let behind = self.behind(kind)?;
            let mut last = behind.iter().copied();
            loop {
                let before = after;
                let image = match self.db.next(task, after)? {
                    Some(image) => {
                        after = Some(image);
                        if behind.contains(&image) {
                            continue;
                        }
                        image
                    }
                    None => match last.next() {
                        Some(image) => image,
                        None => break,
                    },
                };
                if self.held.contains(&image) {
                    continue;
                }
                let Some(found) = self.db.image(image)? else {
                    continue;
                };
                match workers.work(&loaded.worker, loaded.run, kind, image, &found.path) {
                    Sent::Id(id) => {
                        let long =
                            is_pdf(&found.path) || (kind == WorkKind::Text && found.size > LARGE);
                        self.jobs[i] = Some(Job {
                            id,
                            image,
                            kind,
                            file: (found.size, found.modified),
                            worker: loaded.worker,
                            run: loaded.run,
                            model: loaded.model,
                            started: now,
                            apart: long,
                        });
                        continue 'kinds;
                    }
                    Sent::NotNow => {
                        self.resume[i] = before;
                        continue 'kinds;
                    }
                    Sent::Wait => {
                        self.held.insert(image);
                        waits += 1;
                        if waits >= WAITS_PER_STEP {
                            self.resume[i] = after;
                            continue 'kinds;
                        }
                    }
                    sent => {
                        match sent {
                            // Also what a drive taken away leaves on Linux,
                            // an empty folder: text stays until the index
                            // says that the file is gone.
                            Sent::Gone if self.db.text(image)?.is_some() => {
                                self.held.insert(image);
                            }
                            Sent::Gone => self.db.delete_image(image)?,
                            Sent::NoAccess => {
                                self.not_read(&loaded.worker, image, NO_ACCESS);
                                self.leave(image, task, WorkState::NoAccess)?;
                            }
                            Sent::OnlineOnly => self.leave(image, task, WorkState::OnlineOnly)?,
                            Sent::Refused(reason) => {
                                self.fail_try(&loaded.worker, image, kind, &reason)?;
                                waits_again = true;
                            }
                            Sent::Id(_) | Sent::NotNow | Sent::Wait => {}
                        }
                        refused += 1;
                        if refused >= REFUSED_PER_STEP {
                            continue 'kinds;
                        }
                    }
                }
            }
            self.drained[i] = from_start && !waits_again;
        }
        Ok(())
    }

    /// Takes a worker's answer: a loaded or refused model, or the result
    /// for the image that is out. Any other answer is dropped.
    ///
    /// `from` is the plugin that sent it: request numbers are known to
    /// every plugin, so only the worker that was asked is listened to.
    pub fn answer(
        &mut self,
        from: &str,
        id: RequestId,
        answer: Answer,
        now: Instant,
    ) -> Vec<Event> {
        let answer = match answer {
            Answer::ModelLoaded => {
                self.model_answer(from, id, None);
                return Vec::new();
            }
            Answer::ModelRefused(reason) => {
                self.model_answer(from, id, Some(reason));
                return Vec::new();
            }
            other => other,
        };
        let ours = |job: &mut Job| job.id == id && job.worker == from;
        let Some(job) = self.jobs.iter_mut().find_map(|job| job.take_if(ours)) else {
            return Vec::new();
        };
        if matches!(answer, Answer::GivenBack) {
            self.held.insert(job.image);
            if !self.given_back.insert(job.image) {
                self.fail_answer(&job.worker, job.image, job.kind, STOPPED);
            }
            return std::mem::take(&mut self.events);
        }
        if !job.apart {
            self.record(&job.worker, now.saturating_duration_since(job.started));
        }
        self.hung
            .retain(|(image, kind, _)| (*image, *kind) != (job.image, job.kind));
        // It changed meanwhile: it still waits, and is read again.
        if let Ok(Some(now)) = self.db.image(job.image)
            && (now.size, now.modified) != job.file
        {
            self.search_again();
            return std::mem::take(&mut self.events);
        }
        let model = job.model;
        let stored = match (job.kind, answer) {
            (WorkKind::Ocr | WorkKind::Text, Answer::Text { text, cut, boxes }) => {
                self.db.put_read_text(
                    job.image,
                    &TextRecord {
                        model,
                        text,
                        boxes: boxes.into_iter().map(Line::from).collect(),
                    },
                    task_of(job.kind),
                    cut,
                )
            }
            (
                WorkKind::Tag,
                Answer::Tags {
                    categories,
                    description,
                },
            ) => self.db.put_tags(
                job.image,
                &TagRecord {
                    model,
                    categories,
                    description,
                },
            ),
            (_, Answer::Failed(reason)) => {
                self.fail_answer(&job.worker, job.image, job.kind, &reason);
                return std::mem::take(&mut self.events);
            }
            _ => {
                let reason = "The worker gave an answer of another kind.";
                self.fail_answer(&job.worker, job.image, job.kind, reason);
                return std::mem::take(&mut self.events);
            }
        };
        match stored {
            Ok(()) => {
                self.given_back.remove(&job.image);
                if let Some(i) = slot_of(job.kind) {
                    self.slots[i].finished.push_back(now);
                    self.per_minute(job.kind, now);
                }
            }
            Err(media_db::Error::Refused(_)) => {
                let reason = "The worker's answer was over a limit.";
                self.fail_answer(&job.worker, job.image, job.kind, reason);
            }
            // The image is gone or the store is locked: nothing to keep.
            Err(e) => self.note(&e),
        }
        std::mem::take(&mut self.events)
    }

    fn model_answer(&mut self, from: &str, id: RequestId, refused: Option<String>) {
        for slot in &mut self.slots {
            if let Model::Loading(loaded, asked) = &slot.model
                && *asked == id
                && loaded.worker == from
            {
                slot.model = match refused {
                    None => Model::Loaded(loaded.clone()),
                    Some(reason) => Model::Refused(loaded.clone(), reason),
                };
                return;
            }
        }
    }

    /// A worker stood still on this file: it goes behind the others, or is
    /// failed.
    fn hung_on(&mut self, image: ImageId, kind: WorkKind) -> media_db::Result<()> {
        self.search_again();
        let ours = |(i, k, _): &(ImageId, WorkKind, u32)| (*i, *k) == (image, kind);
        let at = self.hung.iter().position(ours);
        let times = at.map_or(0, |at| self.hung.remove(at).2) + 1;
        if times < HANGS {
            self.hung.push((image, kind, times));
            return Ok(());
        }
        match self.db.failed(image, task_of(kind), HUNG) {
            Ok(_) | Err(media_db::Error::NoImage) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// The files that go behind the others for a kind of work and still
    /// wait.
    fn behind(&mut self, kind: WorkKind) -> media_db::Result<Vec<ImageId>> {
        let mut behind = Vec::new();
        for (image, _, _) in self.hung.iter().filter(|(_, k, _)| *k == kind) {
            let work = self.db.work(*image, task_of(kind))?;
            if work.is_some_and(|w| w.state == WorkState::Waiting) {
                behind.push(*image);
            }
        }
        // Gone or done another way.
        self.hung
            .retain(|(image, k, _)| *k != kind || behind.contains(image));
        Ok(behind)
    }

    /// The image is not opened now; it has not failed.
    fn leave(&self, image: ImageId, task: Task, state: WorkState) -> media_db::Result<()> {
        match self.db.set_aside(image, task, state) {
            Err(media_db::Error::NoImage) => Ok(()),
            other => other,
        }
    }

    /// Counts a failed try; the image waits again until it has had its
    /// tries.
    fn fail_try(
        &mut self,
        worker: &str,
        image: ImageId,
        kind: WorkKind,
        reason: &str,
    ) -> media_db::Result<()> {
        self.not_read(worker, image, reason);
        let task = task_of(kind);
        self.search_again();
        match self.db.failed(image, task, reason) {
            Ok(tries) if tries < TRIES => self.db.waiting(image, task),
            Ok(_) | Err(media_db::Error::NoImage) => Ok(()),
            Err(e) => Err(e),
        }
    }

    fn fail_answer(&mut self, worker: &str, image: ImageId, kind: WorkKind, reason: &str) {
        if let Err(e) = self.fail_try(worker, image, kind, reason) {
            self.note(&e);
        }
    }

    /// An image may wait again: the next step searches from the start.
    fn search_again(&mut self) {
        self.resume = Default::default();
        self.drained = Default::default();
    }

    fn health(&mut self, worker: &str) -> &mut WorkerHealth {
        let config = &self.config;
        self.health.entry(worker.to_owned()).or_insert_with(|| {
            WorkerHealth::new(config.clone())
                .or_else(|_| WorkerHealth::new(HealthConfig::default()))
                .expect("default health settings")
        })
    }

    fn record(&mut self, worker: &str, took: Duration) {
        let event = match self.health(worker).record_work(took) {
            Some(FlagChange::Raised {
                now_per_min,
                normal_per_min,
            }) => Event::Slow {
                worker: worker.to_owned(),
                now_per_min,
                normal_per_min,
            },
            Some(FlagChange::Cleared) => Event::Recovered {
                worker: worker.to_owned(),
            },
            None => return,
        };
        self.events.push(event);
    }
}

#[cfg(test)]
#[path = "queue_tests.rs"]
mod tests;
