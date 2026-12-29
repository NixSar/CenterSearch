//! The library a CenterSearch plugin is built on.
//!
//! A plugin is a program the CenterSearch service starts. It talks to the
//! service over its standard input and output. The plugin implements
//! [`Plugin`] and hands it to [`run`]; this library does the rest: the
//! handshake, reading and checking every message, answering pings, sending
//! the rows, and ending when the service says so or goes away.
//!
//! ```no_run
//! use plugin_sdk::{Plugin, PluginRow, RowOpen, Search};
//!
//! struct Hello;
//!
//! impl Plugin for Hello {
//!     fn search(&mut self, search: &Search) -> Result<Vec<PluginRow>, String> {
//!         Ok(vec![PluginRow {
//!             title: format!("You typed {}", search.text()),
//!             detail: String::new(),
//!             open: RowOpen::Nothing,
//!         }])
//!     }
//! }
//!
//! fn main() {
//!     plugin_sdk::run("Hello", Hello)
//! }
//! ```
//!
//! The plugin starts in an empty folder it may only read, and has no
//! place to write to. Its own folder, with its program and `plugin.toml`,
//! is read only.
//!
//! The search runs on a thread of its own, so pings are answered while it
//! works. A search the service no longer wants is marked
//! ([`Search::is_cancelled`]); its rows are not sent. A panic in the
//! plugin's code ends the program, which the service sees as a crash.

use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

use core_protocol::ProtocolError;
use core_protocol::frame;
use core_protocol::handshake::{Hello, HelloReply};
use core_protocol::message::{
    ImageId, MAX_MESSAGE, MAX_NAME, MAX_PLUGIN_ROWS, RequestId, ServiceToWorker, Tagged, TextRead,
    WorkerTask, WorkerToService,
};
use core_protocol::validate::Validate;
use serde::Serialize;

pub use core_protocol::images::{Hardware, WorkKind};
pub use core_protocol::message::{
    CategoryScore, MAX_WORK_TEXT, PluginRow, RowOpen, Setting, SettingValue, TextBox,
};

#[allow(unsafe_code)]
mod sys;

/// Takes the files the service opened and handed over, by the number a
/// message names. For a program the service starts as it starts plugins.
pub use sys::files as handed_files;

/// Gives the image the service opened for a task, by the number the task
/// names. Called on the thread that reads the service's messages.
pub type Files = Box<dyn FnMut(u64) -> io::Result<File>>;

/// What a plugin does. A search plugin writes [`Plugin::search`]; a worker
/// writes [`Plugin::load_model`] and [`Plugin::work`].
pub trait Plugin: Send + 'static {
    /// The plugin's settings, as the user set them (the ones its
    /// `plugin.toml` offers). Called once after start and after each
    /// change. An error is shown to the user.
    fn apply_settings(&mut self, values: &[Setting]) -> Result<(), String> {
        let _ = values;
        Ok(())
    }

    /// Rows for a search. At most [`Search::rows`] are sent; titles and
    /// details longer than the protocol carries are cut, and rows it would
    /// refuse (an empty title, a link that is not `http`/`https`) are
    /// left out. An error is logged by the service.
    fn search(&mut self, search: &Search) -> Result<Vec<PluginRow>, String> {
        let _ = search;
        Ok(Vec::new())
    }

    /// What a worker runs on: the GPU or CPU and its
    /// memory. Asked each time the plugin has taken its settings, and shown
    /// to the user.
    fn hardware(&mut self) -> Option<Hardware> {
        None
    }

    /// Loads the plugin's model file for a kind of work. The path is in the
    /// plugin's own folder. An error disables the plugin and is shown to
    /// the user.
    fn load_model(&mut self, task: WorkKind, path: &Path) -> Result<(), String> {
        let _ = (task, path);
        Err("This plugin does no work on files.".into())
    }

    /// Works on one file. The answer is [`Done::Text`] for
    /// [`WorkKind::Ocr`] and [`WorkKind::Text`], and [`Done::Tags`] for
    /// [`WorkKind::Tag`]. An error is counted as a failed try for this file.
    fn work(&mut self, work: &mut Work) -> Result<Done, String> {
        let _ = work;
        Err("This plugin does no work on files.".into())
    }
}

/// One image the service hands over to be worked on.
pub struct Work {
    kind: WorkKind,
    extension: String,
    file: File,
    categories: Vec<String>,
    cancelled: Arc<AtomicBool>,
    /// Sends a step to the service.
    progress: Arc<dyn Fn() + Send + Sync>,
}

impl Work {
    pub fn kind(&self) -> WorkKind {
        self.kind
    }

    /// The image's extension in small letters, such as `png`. Its name and
    /// folder are not sent.
    pub fn extension(&self) -> &str {
        &self.extension
    }

    /// The image, opened for reading by the service. The plugin cannot
    /// open it itself.
    pub fn file(&mut self) -> &mut File {
        &mut self.file
    }

    /// The user's categories, for [`WorkKind::Tag`].
    pub fn categories(&self) -> &[String] {
        &self.categories
    }

    /// The service no longer wants this work: it may stop.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// Tells the service that the work goes forward. For work that can take
    /// minutes: after each page, and after each model loaded within it. A
    /// plugin counts as hung after `hung_after_minutes` of its
    /// `plugin.toml` without a step.
    pub fn step(&self) {
        (self.progress)();
    }
}

/// What came of the work on one image. `model` names the model that did it.
pub enum Done {
    Text {
        model: String,
        /// At most [`MAX_WORK_TEXT`] bytes.
        text: String,
        /// The file has more text than this.
        cut: bool,
        /// The lines of a picture and where they are.
        boxes: Vec<TextBox>,
    },
    Tags {
        model: String,
        categories: Vec<CategoryScore>,
        description: Option<String>,
    },
    /// The plugin itself can go no further, as after a fault of the
    /// GPU. The image waits, and the service starts the plugin
    /// again. The reason goes after "because", without a full stop.
    GiveBack(String),
}

/// One search the service asks for.
pub struct Search {
    text: String,
    rows: u32,
    cancelled: Arc<AtomicBool>,
}

impl Search {
    /// The search term as typed.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Rows the service takes at most.
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// The service no longer wants this search: a long search may stop.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }
}

/// Runs the plugin on standard input and output until the service ends it.
/// `name` is shown to the user when the service refuses the plugin. Never
/// returns: the program ends with code 0 when the service says so or goes
/// away, 1 when the connection fails, 101 when the plugin's code panics.
pub fn run<P: Plugin>(name: &str, plugin: P) -> ! {
    // A panic in the plugin's own code ends the program at once, so the
    // service does not take it for alive until its next message.
    let code = match serve_with(
        name,
        plugin,
        io::stdin().lock(),
        io::stdout(),
        || std::process::exit(101),
        sys::files(),
    ) {
        Ok(()) => 0,
        Err(Ended::Panicked) => 101,
        Err(Ended::Failed(e)) => {
            eprintln!("{name}: {e}");
            1
        }
    };
    std::process::exit(code)
}

/// Why [`serve`] ended other than by the service's word.
#[derive(Debug)]
pub enum Ended {
    /// The connection failed or the service sent something invalid.
    Failed(String),
    /// The plugin's own code panicked.
    Panicked,
}

enum Job {
    Settings {
        id: RequestId,
        values: Vec<Setting>,
    },
    Search {
        id: RequestId,
        search: Search,
    },
    Load {
        id: RequestId,
        task: WorkKind,
        path: String,
    },
    Task {
        id: RequestId,
        image: ImageId,
        file: io::Result<File>,
        kind: WorkKind,
        extension: String,
        categories: Vec<String>,
        cancelled: Arc<AtomicBool>,
    },
}

/// [`run`] over any channel: reads the service's messages from `input`,
/// writes the answers to `output`. Returns once the service says
/// `Shutdown` or closes its end. No image is handed over on such a
/// channel: work on one fails.
pub fn serve<P, R, W>(name: &str, plugin: P, input: R, output: W) -> Result<(), Ended>
where
    P: Plugin,
    R: Read,
    W: Write + Send + 'static,
{
    let files = Box::new(|_| Err(io::Error::other("no image is handed over here")));
    serve_with(name, plugin, input, output, || {}, files)
}

/// [`serve`], calling `on_panic` as soon as the plugin's own code panics
/// and taking the handed images from `files`.
fn serve_with<P, R, W>(
    name: &str,
    plugin: P,
    mut input: R,
    output: W,
    on_panic: fn(),
    mut files: Files,
) -> Result<(), Ended>
where
    P: Plugin,
    R: Read,
    W: Write + Send + 'static,
{
    let failed = |e: ProtocolError| Ended::Failed(e.to_string());
    let output = Arc::new(Mutex::new(output));
    send(&output, &Hello::plugin(name)).map_err(failed)?;
    match frame::read_frame::<_, HelloReply>(&mut input).map_err(failed)? {
        HelloReply::Accepted => {}
        HelloReply::Refused(r) => return Err(Ended::Failed(r.user_message(name))),
    }

    let (jobs, job_rx) = mpsc::channel::<Job>();
    let worker_out = Arc::clone(&output);
    let worker = thread::Builder::new()
        .name("plugin work".into())
        .spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                work(plugin, job_rx, worker_out);
            }));
            if let Err(e) = r {
                on_panic();
                std::panic::resume_unwind(e);
            }
        })
        .map_err(|e| Ended::Failed(e.to_string()))?;
    let mut searches: Vec<(RequestId, Arc<AtomicBool>)> = Vec::new();

    let result = loop {
        if worker.is_finished() {
            break Err(Ended::Panicked);
        }
        let msg = match frame::read_frame::<_, ServiceToWorker>(&mut input) {
            Ok(m) => m,
            Err(ProtocolError::Closed) => break Ok(()),
            Err(e) => break Err(failed(e)),
        };
        searches.retain(|(_, c)| Arc::strong_count(c) > 1);
        let sent = match msg {
            ServiceToWorker::Ping { id } => send(&output, &WorkerToService::Pong { id }),
            ServiceToWorker::Shutdown => break Ok(()),
            ServiceToWorker::CancelTask { id } => {
                for (_, c) in searches.iter().filter(|(s, _)| *s == id) {
                    c.store(true, Ordering::Relaxed);
                }
                Ok(())
            }
            ServiceToWorker::Settings { id, values } => {
                jobs.send(Job::Settings { id, values }).ok();
                Ok(())
            }
            ServiceToWorker::Search { id, text, rows } => {
                let cancelled = Arc::new(AtomicBool::new(false));
                searches.push((id, Arc::clone(&cancelled)));
                let search = Search {
                    text,
                    rows,
                    cancelled,
                };
                jobs.send(Job::Search { id, search }).ok();
                Ok(())
            }
            ServiceToWorker::LoadModel { id, task, path } => {
                jobs.send(Job::Load { id, task, path }).ok();
                Ok(())
            }
            ServiceToWorker::Task(task) => {
                let cancelled = Arc::new(AtomicBool::new(false));
                searches.push((task.id(), Arc::clone(&cancelled)));
                let (id, image, number, kind, extension, categories) = match task {
                    WorkerTask::Ocr {
                        id,
                        image,
                        file,
                        extension,
                    } => (id, image, file, WorkKind::Ocr, extension, Vec::new()),
                    WorkerTask::Tag {
                        id,
                        image,
                        file,
                        extension,
                        categories,
                    } => (id, image, file, WorkKind::Tag, extension, categories),
                    WorkerTask::Text {
                        id,
                        image,
                        file,
                        extension,
                    } => (id, image, file, WorkKind::Text, extension, Vec::new()),
                };
                let job = Job::Task {
                    id,
                    image,
                    file: files(number),
                    kind,
                    extension,
                    categories,
                    cancelled,
                };
                jobs.send(job).ok();
                Ok(())
            }
        };
        if let Err(e) = sent {
            break Err(failed(e));
        }
    };
    drop(jobs);
    match result {
        Ok(()) => {
            // Work under way finishes; its answer may no longer be read.
            if worker.join().is_err() {
                return Err(Ended::Panicked);
            }
            Ok(())
        }
        Err(e) => Err(e),
    }
}

/// The answer to what the service cancelled: the plugin is free again.
const CANCELLED: &str = "It was cancelled.";

fn failed(id: RequestId, reason: String) -> WorkerToService {
    let reason = clip(reason, MAX_MESSAGE);
    WorkerToService::TaskFailed {
        id,
        reason: match reason.trim().is_empty() {
            true => "No reason was given.".into(),
            false => reason,
        },
    }
}

fn work<P, W>(mut plugin: P, jobs: mpsc::Receiver<Job>, output: Arc<Mutex<W>>)
where
    P: Plugin,
    W: Write + Send + 'static,
{
    let steps = Arc::clone(&output);
    let progress: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        // A closed channel is noticed when the answer is sent.
        let _ = send(&steps, &WorkerToService::Progress);
    });
    let mut told = None;
    let mut set_up = false;
    for job in jobs {
        let answer = match job {
            Job::Load { id, task, path } => match plugin.load_model(task, Path::new(&path)) {
                Ok(()) => WorkerToService::ModelLoaded { id },
                Err(reason) => {
                    let reason = clip(reason, MAX_MESSAGE);
                    WorkerToService::ModelRefused {
                        id,
                        reason: match reason.trim().is_empty() {
                            true => "No reason was given.".into(),
                            false => reason,
                        },
                    }
                }
            },
            Job::Task {
                id,
                image,
                file,
                kind,
                extension,
                categories,
                cancelled,
            } => {
                let answer = match file {
                    _ if cancelled.load(Ordering::Relaxed) => failed(id, CANCELLED.into()),
                    Err(e) => failed(id, format!("The image was not handed over: {e}.")),
                    Ok(file) => {
                        let mut work = Work {
                            kind,
                            extension,
                            file,
                            categories,
                            cancelled,
                            progress: Arc::clone(&progress),
                        };
                        let done = plugin.work(&mut work);
                        match (kind, done) {
                            _ if work.is_cancelled() => failed(id, CANCELLED.into()),
                            (
                                WorkKind::Ocr | WorkKind::Text,
                                Ok(Done::Text {
                                    model,
                                    text,
                                    cut,
                                    boxes,
                                }),
                            ) => WorkerToService::TextRead(TextRead {
                                task: id,
                                image,
                                model,
                                text,
                                cut,
                                boxes,
                            }),
                            (
                                WorkKind::Tag,
                                Ok(Done::Tags {
                                    model,
                                    categories,
                                    description,
                                }),
                            ) => WorkerToService::Tagged(Tagged {
                                task: id,
                                image,
                                model,
                                categories,
                                description,
                            }),
                            (_, Ok(Done::GiveBack(reason))) => WorkerToService::GivenBack {
                                id,
                                reason: clip(reason, MAX_MESSAGE),
                            },
                            (_, Ok(_)) => failed(id, "The answer was of another kind.".into()),
                            (_, Err(reason)) => failed(id, reason),
                        }
                    }
                };
                match answer.validate() {
                    Ok(()) => answer,
                    Err(_) => failed(id, "The answer was over a limit.".into()),
                }
            }
            Job::Settings { id, values } => match plugin.apply_settings(&values) {
                Ok(()) => {
                    set_up = true;
                    WorkerToService::SettingsApplied { id }
                }
                Err(reason) => WorkerToService::TaskFailed {
                    id,
                    reason: clip(reason, MAX_MESSAGE),
                },
            },
            Job::Search { id, search } => {
                let found = match search.is_cancelled() {
                    true => Ok(Vec::new()),
                    false => plugin.search(&search),
                };
                match found {
                    _ if search.is_cancelled() => failed(id, CANCELLED.into()),
                    Ok(rows) => WorkerToService::SearchRows {
                        id,
                        rows: tidy(rows, search.rows),
                        done: true,
                    },
                    Err(reason) => WorkerToService::TaskFailed {
                        id,
                        reason: clip(reason, MAX_MESSAGE),
                    },
                }
            }
        };
        // A closed channel ends the reading side too.
        if send(&output, &answer).is_err() {
            return;
        }
        // What it runs on follows from its settings, and may change with
        // any work after them.
        if set_up
            && let Some(hardware) = plugin.hardware()
            && hardware.validate().is_ok()
            && told.as_ref() != Some(&hardware)
        {
            if send(&output, &WorkerToService::Hardware(hardware.clone())).is_err() {
                return;
            }
            told = Some(hardware);
        }
    }
}

/// The rows as the service takes them: at most `max`, text cut to the
/// limits, rows it would refuse left out.
fn tidy(rows: Vec<PluginRow>, max: u32) -> Vec<PluginRow> {
    rows.into_iter()
        .map(|mut r| {
            r.title = clip(r.title, MAX_NAME);
            r.detail = clip(r.detail, MAX_MESSAGE);
            r
        })
        .filter(|r| r.validate().is_ok())
        .take(max.min(MAX_PLUGIN_ROWS) as usize)
        .collect()
}

fn clip(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut end = max;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        s.truncate(end);
    }
    s
}

/// Sends one whole message; the lock keeps two threads' messages apart.
fn send<W: Write, T: Serialize + Validate>(
    output: &Mutex<W>,
    msg: &T,
) -> Result<(), ProtocolError> {
    let mut out = output.lock().unwrap_or_else(|p| p.into_inner());
    frame::write_frame(&mut *out, msg)?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod worker_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use core_protocol::handshake::{Refusal, Role, check_plugin_hello};
    use std::io::{PipeReader, PipeWriter};
    use std::time::Duration;

    struct Echo {
        limit: usize,
        slow: Duration,
    }

    impl Plugin for Echo {
        fn apply_settings(&mut self, values: &[Setting]) -> Result<(), String> {
            for v in values {
                match (v.key.as_str(), &v.value) {
                    ("limit", SettingValue::Int(n)) => self.limit = *n as usize,
                    ("slow_ms", SettingValue::Int(n)) => {
                        self.slow = Duration::from_millis(*n as u64)
                    }
                    _ => return Err(format!("unknown setting {}", v.key)),
                }
            }
            Ok(())
        }

        fn search(&mut self, search: &Search) -> Result<Vec<PluginRow>, String> {
            if search.text() == "panic" {
                panic!("asked to");
            }
            if search.text() == "fail" {
                return Err("cannot".into());
            }
            thread::sleep(self.slow);
            let mut rows: Vec<PluginRow> = (0..self.limit)
                .map(|i| PluginRow {
                    title: format!("{} {i}", search.text()),
                    detail: "d".repeat(MAX_MESSAGE + 10),
                    open: RowOpen::Nothing,
                })
                .collect();
            rows.push(PluginRow {
                title: "bad link".into(),
                detail: String::new(),
                open: RowOpen::Link("file:///etc/passwd".into()),
            });
            Ok(rows)
        }
    }

    struct Service {
        from: PipeReader,
        to: PipeWriter,
        plugin: thread::JoinHandle<Result<(), Ended>>,
    }

    fn start(reply: HelloReply) -> Service {
        let (from, plugin_out) = io::pipe().unwrap();
        let (plugin_in, to) = io::pipe().unwrap();
        let plugin = thread::spawn(move || {
            let echo = Echo {
                limit: 3,
                slow: Duration::ZERO,
            };
            serve("Echo", echo, plugin_in, plugin_out)
        });
        let mut s = Service { from, to, plugin };
        let hello: Hello = frame::read_frame(&mut s.from).unwrap();
        assert_eq!(check_plugin_hello(&hello), Ok(()));
        assert_eq!(hello.part, "Echo");
        assert_eq!(hello.role, Role::Plugin);
        frame::write_frame(&mut s.to, &reply).unwrap();
        s
    }

    impl Service {
        fn send(&mut self, m: ServiceToWorker) {
            frame::write_frame(&mut self.to, &m).unwrap();
        }
        fn read(&mut self) -> WorkerToService {
            frame::read_frame(&mut self.from).unwrap()
        }
    }

    fn search(id: RequestId, text: &str, rows: u32) -> ServiceToWorker {
        ServiceToWorker::Search {
            id,
            text: text.into(),
            rows,
        }
    }

    #[test]
    fn answers_pings_settings_and_searches() {
        let mut s = start(HelloReply::Accepted);
        s.send(ServiceToWorker::Ping { id: 1 });
        assert_eq!(s.read(), WorkerToService::Pong { id: 1 });
        s.send(search(2, "cat", 100));
        let WorkerToService::SearchRows { id, rows, done } = s.read() else {
            panic!()
        };
        assert_eq!(
            (id, done, rows.len()),
            (2, true, 3),
            "the bad link is left out"
        );
        assert_eq!(rows[0].title, "cat 0");
        assert_eq!(rows[0].detail.len(), MAX_MESSAGE);
        s.send(ServiceToWorker::Settings {
            id: 3,
            values: vec![Setting {
                key: "limit".into(),
                value: SettingValue::Int(500),
            }],
        });
        assert_eq!(s.read(), WorkerToService::SettingsApplied { id: 3 });
        s.send(search(4, "dog", 7));
        let WorkerToService::SearchRows { rows, .. } = s.read() else {
            panic!()
        };
        assert_eq!(rows.len(), 7, "no more rows than asked for");
        s.send(ServiceToWorker::Settings {
            id: 5,
            values: vec![Setting {
                key: "other".into(),
                value: SettingValue::Bool(true),
            }],
        });
        assert!(matches!(
            s.read(),
            WorkerToService::TaskFailed { id: 5, .. }
        ));
        s.send(search(6, "fail", 10));
        assert!(matches!(
            s.read(),
            WorkerToService::TaskFailed { id: 6, .. }
        ));
        s.send(ServiceToWorker::Shutdown);
        assert!(s.plugin.join().unwrap().is_ok());
    }

    #[test]
    fn pings_are_answered_during_a_slow_search_and_cancelled_rows_are_not_sent() {
        let mut s = start(HelloReply::Accepted);
        s.send(ServiceToWorker::Settings {
            id: 1,
            values: vec![Setting {
                key: "slow_ms".into(),
                value: SettingValue::Int(400),
            }],
        });
        assert_eq!(s.read(), WorkerToService::SettingsApplied { id: 1 });
        s.send(search(2, "slow", 10));
        s.send(ServiceToWorker::Ping { id: 3 });
        assert_eq!(s.read(), WorkerToService::Pong { id: 3 });
        s.send(ServiceToWorker::CancelTask { id: 2 });
        s.send(search(4, "next", 10));
        assert!(
            matches!(s.read(), WorkerToService::TaskFailed { id: 2, .. }),
            "the cancelled search says that it is over"
        );
        let WorkerToService::SearchRows { id, .. } = s.read() else {
            panic!()
        };
        assert_eq!(id, 4);
        drop(s.to);
        assert!(s.plugin.join().unwrap().is_ok(), "a closed channel ends it");
    }

    #[test]
    fn a_panic_in_the_plugin_ends_it() {
        let mut s = start(HelloReply::Accepted);
        s.send(search(1, "panic", 10));
        // The panic is noticed at the next message.
        thread::sleep(Duration::from_millis(200));
        s.send(ServiceToWorker::Ping { id: 2 });
        assert!(matches!(s.plugin.join().unwrap(), Err(Ended::Panicked)));
    }

    #[test]
    fn a_refusal_ends_it_with_the_message() {
        let s = start(HelloReply::Refused(Refusal::PluginProtocolMismatch {
            expected: 2,
            got: 1,
        }));
        match s.plugin.join().unwrap() {
            Err(Ended::Failed(m)) => {
                assert_eq!(
                    m,
                    "Echo is made for a different version of CenterSearch. Install the version made for this one."
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_bad_message_ends_it() {
        let mut s = start(HelloReply::Accepted);
        s.send(search(1, "x", 0));
        assert!(matches!(s.plugin.join().unwrap(), Err(Ended::Failed(_))));
    }
}
