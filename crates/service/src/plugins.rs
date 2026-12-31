//! Plugins: separate programs in the plugins folder, started by the
//! service with as few rights as the system allows, talked to over their
//! standard input and output, watched, restarted and turned off.
//!
//! Each running plugin has three threads: one writes to it (from a queue,
//! so no caller ever waits on it), one reads its messages, one passes its
//! error output to the log. The `plugins` thread starts plugins that are
//! on and restarts what stopped or stood still.
//!
//! A plugin is judged by its steps, not by the clock: it has started,
//! taken its settings, loaded a model, done a page, a file or a search.
//! While it has work and steps come it is left alone, however slow it is.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ai_runtime::queue::End;
use core_protocol::ProtocolError;
use core_protocol::description::{self, PluginDescription};
use core_protocol::frame;
use core_protocol::handshake::{Hello, HelloReply, PLUGIN_PROTOCOL_VERSION, check_plugin_hello};
use core_protocol::health::{FlagChange, HealthConfig, WorkerHealth};
use core_protocol::images::{Hardware, WorkKind};
use core_protocol::message::{
    MAX_LABEL, MAX_MESSAGE, MAX_PLUGIN_ROWS, MAX_PLUGINS, NetworkAccess, Notice, PluginKind,
    PluginRow, PluginSetting, PluginState, PluginStatus, RequestId, ServiceToWorker, Setting,
    SettingValue, WorkerTask, WorkerToService,
};

use index_store::VolumeId;

use crate::Shared;
use crate::drives::UNKNOWN;
use crate::images::Place;
use crate::settings::{PluginConf, Settings};

/// How long things may take. [`PluginTiming::default`] is a release's.
#[derive(Debug, Clone)]
pub struct PluginTiming {
    /// A running plugin is pinged this often.
    pub ping_every: Duration,
    /// A minute of a plugin's `hung_after_minutes`.
    pub hung_minute: Duration,
    /// A search is shown without a plugin whose first rows take longer.
    pub first_rows: Duration,
    /// The same for all its rows.
    pub all_rows: Duration,
    /// Wait before a stopped plugin starts again, or one that could not be
    /// started; doubles each time, up to `restart_max`.
    pub restart_first: Duration,
    pub restart_max: Duration,
    /// `crashes` stops within this turn a plugin off.
    pub crash_window: Duration,
    pub crashes: usize,
    /// When a worker counts as slow.
    pub work: HealthConfig,
    /// The files worked on are taken from the index this often.
    pub pass_every: Duration,
    /// A file is worked on once it was not changed for this long.
    pub settled_after: Duration,
}

impl Default for PluginTiming {
    fn default() -> Self {
        Self {
            work: HealthConfig::default(),
            pass_every: Duration::from_secs(600),
            settled_after: Duration::from_secs(60),
            ping_every: Duration::from_secs(30),
            hung_minute: Duration::from_secs(60),
            first_rows: Duration::from_secs(2),
            all_rows: Duration::from_secs(10),
            restart_first: Duration::from_secs(5),
            restart_max: Duration::from_secs(300),
            crash_window: Duration::from_secs(600),
            crashes: 3,
        }
    }
}

/// Error output of one plugin passed to the log per minute, at most.
const ERROR_BYTES_PER_MINUTE: usize = 64 * 1024;
/// Messages waiting to be written to one plugin, at most.
const QUEUE: usize = 64;
/// Messages from all plugins waiting to be looked at, at most: a plugin that
/// sends more waits.
const EVENTS: usize = 256;
/// How often the plugins thread looks around.
const TICK: Duration = Duration::from_millis(50);
/// Time between two looks that counts as a plugin standing still, at most:
/// a longer gap is the computer's sleep.
const LONGEST_GAP: Duration = Duration::from_secs(5);
/// How often the plugins folder is looked at for new, changed and removed
/// plugin files.
const SYNC_EVERY: Duration = Duration::from_secs(2);
/// Minutes a plugin may stand still while it loads its model, at most.
const LOAD_MINUTES: u32 = 5;
/// Steps that keep a plugin going within one thing it was asked for, at
/// most. The most real work reports is about 24,000: 2,000 pages with 12
/// each.
const MAX_STEPS: u32 = 100_000;

/// How a plugin program is started: with few rights (a release), or as
/// the service itself (tests on the host).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rights {
    Restricted,
    AsService,
}

/// A plugin program, started.
pub(crate) struct Launched {
    pub input: Box<dyn Write + Send>,
    pub output: Box<dyn Read + Send>,
    pub errors: Box<dyn Read + Send>,
    pub process: Box<dyn Process>,
    /// The system holds it to its declared network access.
    pub network_enforced: bool,
    /// It runs where the system gives it no GPU or NPU.
    pub card_closed: bool,
}

/// What the service needs of a started program.
pub(crate) trait Process: Send {
    fn kill(&mut self);
    /// Gives the program a file the service opened. The number names the
    /// file in the task that follows.
    fn hand(&mut self, file: &File) -> Result<u64, String>;
    /// Closes a file in the program that no task names. On Linux the program
    /// passes over it by itself.
    fn take_back(&mut self, _number: u64) {}
}

impl Process for std::process::Child {
    fn kill(&mut self) {
        let _ = std::process::Child::kill(self);
        let _ = self.wait();
    }

    fn hand(&mut self, file: &File) -> Result<u64, String> {
        #[cfg(windows)]
        return crate::sys::hand_to_child(self, file);
        #[cfg(not(windows))]
        {
            let _ = file;
            Err("no file can be handed to it".into())
        }
    }

    #[cfg(windows)]
    fn take_back(&mut self, number: u64) {
        crate::sys::take_back_from_child(self, number);
    }
}

/// How a plugin is started with regard to the GPU and the NPU, which the
/// system gives only to a user who is signed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Card {
    /// It uses neither.
    Unused,
    /// Where it can use them, or else without them.
    Preferred,
    /// Only where it can use them.
    Required,
}

/// What is needed to start one plugin.
pub(crate) struct LaunchSpec<'a> {
    /// A worker: it runs at below-normal priority.
    pub worker: bool,
    pub card: Card,
    /// Names the plugin's AppContainer (Windows) or cgroup (Linux).
    pub folder: &'a str,
    pub program: &'a Path,
    /// The plugin's unpacked folder, opened to the plugin to read.
    pub plugin_dir: &'a Path,
    pub data_dir: &'a Path,
    pub network: NetworkAccess,
}

/// How much memory a plugin may take on a computer with that much: half of
/// it, and 2 GB at least. A file made to use it all ends the plugin, not
/// the computer.
pub(crate) fn plugin_memory(whole: Option<u64>) -> u64 {
    const LEAST: u64 = 2 << 30;
    whole.map_or(LEAST, |whole| (whole / 2).max(LEAST))
}

/// Why a plugin is not started with [`Card::Required`].
pub(crate) const NOT_SIGNED_IN: &str = "nobody is signed in";
/// How often it is looked whether the user has signed in.
const SIGN_IN_WAIT: Duration = Duration::from_secs(5);
/// How long a plugin goes without the GPU and the NPU after it stopped
/// with them.
const CARD_AGAIN: Duration = Duration::from_secs(5 * 60);

/// Whether this is a setting to use the GPU or the NPU.
fn is_card(setting: &Setting) -> bool {
    matches!(setting.key.as_str(), "gpu" | "npu")
}

/// The settings with the GPU and the NPU turned off.
fn without_card(values: &mut [Setting]) {
    for value in values.iter_mut().filter(|v| is_card(v)) {
        value.value = SettingValue::Bool(false);
    }
}

/// Whether a plugin with these settings uses the GPU or the NPU.
fn wants_card(values: &[Setting]) -> bool {
    values
        .iter()
        .any(|v| is_card(v) && v.value == SettingValue::Bool(true))
}

/// Starts a program with these rights.
pub(crate) fn launch(rights: Rights, spec: &LaunchSpec) -> Result<Launched, String> {
    match rights {
        Rights::AsService => launch_as_service(spec),
        Rights::Restricted => crate::sys::launch_plugin(spec),
    }
}

/// Starts a plugin program as the service itself.
#[cfg(target_os = "linux")]
fn launch_as_service(spec: &LaunchSpec) -> Result<Launched, String> {
    crate::sys::launch_plain(spec)
}

/// Starts a plugin program as the service itself.
#[cfg(not(target_os = "linux"))]
fn launch_as_service(spec: &LaunchSpec) -> Result<Launched, String> {
    let mut cmd = std::process::Command::new(spec.program);
    cmd.current_dir(spec.data_dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        let priority = if spec.worker {
            BELOW_NORMAL_PRIORITY_CLASS
        } else {
            0
        };
        cmd.creation_flags(CREATE_NO_WINDOW | priority);
    }
    let mut child = cmd.spawn().map_err(|e| format!("not started: {e}"))?;
    let (Some(input), Some(output), Some(errors)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        return Err("CenterSearch could not connect to it".into());
    };
    Ok(Launched {
        input: Box::new(input),
        output: Box::new(output),
        errors: Box::new(errors),
        process: Box::new(child),
        network_enforced: false,
        card_closed: false,
    })
}

/// An answer for one search, to the tray connection that asked.
#[derive(Debug)]
pub(crate) enum Answer {
    Rows {
        rows: Vec<PluginRow>,
        done: bool,
    },
    /// No (more) rows: the plugin failed, stopped or was cut off.
    Over,
}

/// One search sent to the plugins that are on.
pub(crate) struct PluginSearch {
    pub answers: Receiver<(String, Answer)>,
    /// Plugin name and folder, per request sent.
    pub asked: Vec<Asked>,
}

pub(crate) struct Asked {
    pub folder: String,
    pub name: String,
    pub id: RequestId,
    pub first_by: Instant,
    pub all_by: Instant,
    pub got: bool,
    /// Rows passed on so far.
    pub sent: u32,
}

enum Event {
    Hello {
        folder: String,
        run: u64,
        hello: Result<Hello, String>,
    },
    Message {
        folder: String,
        run: u64,
        msg: WorkerToService,
    },
    Ended {
        folder: String,
        run: u64,
        why: String,
    },
    /// A line for the log (a plugin's error output).
    Log(String),
}

enum Out {
    Reply(HelloReply),
    Msg(ServiceToWorker),
}

/// What a plugin was asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Settings,
    Model,
    Search,
    /// The text of an image or a document.
    Text,
    Tags,
}

struct Running {
    run: u64,
    queue: SyncSender<Out>,
    process: Mutex<Box<dyn Process>>,
    greeted: bool,
    settings_id: Option<RequestId>,
    ping: Option<RequestId>,
    last_ping: Instant,
    /// What it was asked for and has not answered. It does one thing after
    /// the other: an answer says that all before it is over too.
    out: Vec<(RequestId, Request)>,
    /// How long it has had work since its last step.
    still: Duration,
    /// Its steps since it last ended something it was asked for.
    steps: u32,
    /// It gave an image back: its end is no crash on that image.
    gave_back: bool,
    /// It runs where the system gives it no GPU or NPU.
    card_closed: bool,
}

impl Running {
    /// Whether a message is one to act on: an answer is only while the plugin
    /// was asked for it and has not given it. One that ends what it was asked
    /// is noted. A message that comes with the work is a step. An answer that
    /// is none to what was asked under its number is an error.
    fn takes(&mut self, msg: &WorkerToService) -> Result<bool, &'static str> {
        use Request::{Model, Search, Settings, Tags, Text};
        let (id, ends, fits): (_, _, &[Request]) = match msg {
            WorkerToService::TextRead(done) => (done.task, true, &[Text]),
            WorkerToService::Tagged(tagged) => (tagged.task, true, &[Tags]),
            WorkerToService::SearchRows { id, done, .. } => (*id, *done, &[Search]),
            WorkerToService::SettingsApplied { id } => (*id, true, &[Settings]),
            WorkerToService::ModelLoaded { id } | WorkerToService::ModelRefused { id, .. } => {
                (*id, true, &[Model])
            }
            WorkerToService::GivenBack { id, .. } => (*id, true, &[Text, Tags]),
            WorkerToService::TaskFailed { id, .. } => (*id, true, &[Settings, Search, Text, Tags]),
            WorkerToService::Progress => {
                self.step();
                return Ok(true);
            }
            // A ping is answered beside the work: that is no step.
            WorkerToService::Pong { .. } | WorkerToService::Hardware(_) => return Ok(true),
        };
        let Some((_, asked)) = self.out.iter().find(|(out, _)| *out == id) else {
            return Ok(false);
        };
        if !fits.contains(asked) {
            return Err(NOT_ASKED);
        }
        if ends {
            self.out.retain(|(out, _)| *out > id);
            self.still = Duration::ZERO;
            self.steps = 0;
        } else {
            self.step();
        }
        Ok(true)
    }

    /// A step within the work: it goes on, unless it reports them without
    /// end.
    fn step(&mut self) {
        if !self.out.is_empty() && self.steps < MAX_STEPS {
            self.steps += 1;
            self.still = Duration::ZERO;
        }
    }
}

struct Pending {
    reply: Sender<(String, Answer)>,
    started: Instant,
}

struct Entry {
    desc: Result<PluginDescription, String>,
    on: bool,
    values: Vec<Setting>,
    state: PluginState,
    network_enforced: bool,
    running: Option<Running>,
    start_at: Option<Instant>,
    wait: Duration,
    stops: VecDeque<Instant>,
    /// Until when it goes without the GPU and the NPU.
    card_off: Option<Instant>,
    /// When it is next tried to start it where it can use them, and why the
    /// last try failed.
    card_look: Instant,
    card_failed: String,
    /// Its last run was where it could use them.
    had_card: bool,
    /// The wait after the next failed launch, and why the last one failed;
    /// empty once it said something.
    launch_wait: Duration,
    not_launched: String,
    /// The last run that ended by a crash or was ended because it stood
    /// still.
    ended: Option<(u64, End)>,
    pending: HashMap<RequestId, Pending>,
    health: WorkerHealth,
    /// What it runs on, as it last reported.
    hardware: Option<Hardware>,
    /// Its plugin file's name, and that file's size and time when it was
    /// unpacked.
    file: String,
    stamp: String,
    /// When the file is unpacked again after the system did not allow it,
    /// and the wait before that.
    again: Option<(Instant, Duration)>,
    /// Why the app switched it off; empty when the user did.
    reason: String,
}

/// What follows when a plugin stopped.
#[derive(Debug, PartialEq, Eq)]
enum After {
    /// It is started again.
    Again,
    /// The same, without the GPU and the NPU.
    WithoutCard,
    Off,
}

/// Why there is no unpacked copy of a plugin file.
enum NoCopy {
    /// Nothing is wrong with the file: its old copy is still in use, or the
    /// folder cannot be written.
    ForNow(String),
    Faulty(String),
}

/// A worker plugin, for image work.
pub(crate) struct WorkerInfo {
    pub folder: String,
    pub name: String,
    pub tasks: Vec<WorkKind>,
    /// The model file it brings, by its name in the plugin's folder.
    pub model: Option<String>,
    /// The endings of the documents it reads.
    pub endings: Vec<String>,
    /// It is switched on.
    pub on: bool,
    /// It runs, and the network could not be shut for it.
    pub network_open: bool,
    pub hardware: Option<Hardware>,
}

/// Answers about image work kept for the images thread, at most.
const MAX_RESULTS: usize = 256;

/// A running plugin that asked for no network has none. Where plugins run
/// with the service's own rights nothing is shut and none is claimed.
pub(crate) fn network_shut(rights: Rights, enforced: bool) -> bool {
    rights != Rights::Restricted || enforced
}

impl Entry {
    fn name(&self, folder: &str) -> String {
        match &self.desc {
            Ok(d) => d.name.clone(),
            Err(_) => folder.to_owned(),
        }
    }

    /// It could not be started now and is tried again. Gives the wait until
    /// then.
    fn not_started(&mut self, why: &str, longest: Duration) -> Duration {
        let wait = self.launch_wait;
        self.not_launched = clip(why.to_owned(), MAX_MESSAGE);
        self.state = PluginState::Restarting;
        self.start_at = Some(Instant::now() + wait);
        self.launch_wait = (wait * 2).min(longest);
        wait
    }

    /// Whether it now runs with the GPU or the NPU, as far as the service
    /// knows.
    fn on_card(&self) -> bool {
        self.card_off.is_none()
            && wants_card(&self.values)
            && self.running.as_ref().is_some_and(|r| !r.card_closed)
    }

    /// Its settings, without the GPU and the NPU while it goes without them.
    fn values_now(&self) -> Vec<Setting> {
        let mut values = self.values.clone();
        if self.card_off.is_some() {
            without_card(&mut values);
        }
        values
    }

    /// The settings the running plugin is sent. Where the system gives it no
    /// GPU and no NPU it does not look for them: a driver that fails there
    /// is no fault of the file.
    fn values_sent(&self) -> Vec<Setting> {
        let mut values = self.values_now();
        if self.running.as_ref().is_some_and(|r| r.card_closed) {
            without_card(&mut values);
        }
        values
    }

    /// Counts a stop. One with the GPU or the NPU never switches it off: it
    /// goes on without them.
    fn count_stop(&mut self, now: Instant, t: &PluginTiming) -> After {
        self.stops.push_back(now);
        while self
            .stops
            .front()
            .is_some_and(|s| now.duration_since(*s) > t.crash_window)
        {
            self.stops.pop_front();
        }
        // The first stop within the window waits the shortest time again.
        if self.stops.len() == 1 {
            self.wait = t.restart_first;
        }
        if self.on_card() && self.stops.len() + 1 >= t.crashes {
            self.card_off = Some(now + CARD_AGAIN);
            self.stops.clear();
            return After::WithoutCard;
        }
        match self.stops.len() >= t.crashes {
            true => After::Off,
            false => After::Again,
        }
    }

    /// Whether the time without the GPU and the NPU is over. It lasts while
    /// a file stands still, so that this counts against the file.
    fn card_back(&mut self, now: Instant) -> bool {
        let still = |r: &Running| r.still >= LONGEST_GAP;
        let over = self.card_off.is_some_and(|until| until <= now)
            && !self.running.as_ref().is_some_and(still);
        if over {
            self.card_off = None;
        }
        over
    }

    /// Whether it is time to start it where it can use the GPU or the NPU.
    fn card_due(&self, now: Instant) -> bool {
        self.card_look <= now
            && wants_card(&self.values_now())
            && self
                .running
                .as_ref()
                .is_some_and(|r| r.greeted && r.card_closed)
    }

    /// Adds the time since the last look for a plugin with work. `true`:
    /// it stood still for as long as it may.
    fn stands_still(&mut self, gap: Duration, minute: Duration) -> bool {
        let minutes = match &self.desc {
            Ok(d) => d.hung_after_minutes,
            Err(_) => return false,
        };
        let Some(run) = &mut self.running else {
            return false;
        };
        if run.greeted && run.out.is_empty() {
            run.still = Duration::ZERO;
            return false;
        }
        run.still += gap.min(LONGEST_GAP);
        // What it was asked first is what it does now.
        let loads = matches!(run.out.first(), Some((_, Request::Model)));
        let minutes = if loads {
            minutes.min(LOAD_MINUTES)
        } else {
            minutes
        };
        run.still >= minute * minutes
    }
}

/// Every plugin in the plugins folder.
pub(crate) struct Plugins {
    entries: Mutex<BTreeMap<String, Entry>>,
    events: Mutex<Option<SyncSender<Event>>>,
    /// Workers' answers about image work, with the plugin's folder.
    results: Mutex<VecDeque<(String, WorkerToService)>>,
    /// Told when one is added, and whether that happened since the last
    /// [`Self::await_result`].
    result_came: Condvar,
    result_is_new: AtomicBool,
    /// Who waits for the answer to one task, by its id: that answer is not
    /// among the results.
    waiting: Mutex<HashMap<RequestId, Sender<WorkerToService>>>,
    next_id: AtomicU64,
    next_run: AtomicU64,
    /// When the plugins folder was last looked at.
    synced: Mutex<Option<Instant>>,
    /// When the plugins themselves were.
    looked: Mutex<Instant>,
    /// Held while the plugins are brought in step with their files: two
    /// at once would unpack the same file over each other.
    syncing: Mutex<()>,
    /// The folder of plugin files, beside the program.
    pub files: PathBuf,
    /// The plugins unpacked, one folder each; only the service writes it.
    pub dir: PathBuf,
    pub data_dir: PathBuf,
    pub rights: Rights,
    pub timing: PluginTiming,
}

/// The plugins folder and the plugins' data folders, below the service's
/// data folder.
pub(crate) fn folders(data: &Path) -> (PathBuf, PathBuf) {
    (data.join("plugins"), data.join("plugin-data"))
}

impl Plugins {
    pub fn new(data: &Path, files: &Path, rights: Rights, timing: PluginTiming) -> Self {
        let (dir, data_dir) = folders(data);
        Self {
            entries: Mutex::new(BTreeMap::new()),
            events: Mutex::new(None),
            results: Mutex::new(VecDeque::new()),
            result_came: Condvar::new(),
            result_is_new: AtomicBool::new(false),
            waiting: Mutex::default(),
            next_id: AtomicU64::new(1),
            next_run: AtomicU64::new(1),
            synced: Mutex::new(None),
            looked: Mutex::new(Instant::now()),
            syncing: Mutex::new(()),
            files: files.to_owned(),
            dir,
            data_dir,
            rights,
            timing,
        }
    }

    /// Every worker plugin.
    pub fn workers(&self) -> Vec<WorkerInfo> {
        self.entries()
            .iter()
            .filter_map(|(folder, e)| match &e.desc {
                Ok(d) if d.kind == PluginKind::Worker => Some(WorkerInfo {
                    folder: folder.clone(),
                    name: d.name.clone(),
                    tasks: d.tasks.clone(),
                    model: d.models.first().cloned(),
                    endings: d.endings.clone(),
                    on: e.on,
                    network_open: e.running.is_some()
                        && !network_shut(self.rights, e.network_enforced),
                    hardware: e.hardware.clone(),
                }),
                _ => None,
            })
            .collect()
    }

    /// The number of a worker's current run, when it may be given image
    /// work: it is a worker with no network access, on, and running.
    pub fn worker_run(&self, folder: &str) -> Option<u64> {
        self.run_for_work(self.entries().get(folder)?)
    }

    fn run_for_work(&self, e: &Entry) -> Option<u64> {
        let fit = matches!(&e.desc, Ok(d) if d.kind == PluginKind::Worker
            && d.network == NetworkAccess::None)
            && network_shut(self.rights, e.network_enforced);
        let run = e.running.as_ref().filter(|r| r.greeted)?;
        (fit && e.on).then_some(run.run)
    }

    /// How this run of a worker ended.
    pub fn worker_end(&self, folder: &str, run: u64) -> End {
        let entries = self.entries();
        let ended = entries.get(folder).and_then(|e| e.ended);
        ended
            .filter(|(of, _)| *of == run)
            .map_or(End::ByService, |(_, end)| end)
    }

    /// Has this run of a worker load a model; gives the request's id.
    pub fn load_model(
        &self,
        folder: &str,
        run: u64,
        task: WorkKind,
        path: String,
    ) -> Option<RequestId> {
        let mut entries = self.entries();
        let e = entries.get_mut(folder)?;
        if self.run_for_work(e) != Some(run) {
            return None;
        }
        let run = e.running.as_mut()?;
        let id = self.id();
        let msg = ServiceToWorker::LoadModel { id, task, path };
        run.queue.try_send(Out::Msg(msg)).ok()?;
        run.out.push((id, Request::Model));
        Some(id)
    }

    /// Gives this run of a worker an opened image and the task for it.
    pub fn hand_work(
        &self,
        folder: &str,
        run: u64,
        file: &File,
        task: impl FnOnce(RequestId, u64) -> WorkerTask,
    ) -> Result<RequestId, String> {
        self.hand_to(folder, run, file, task, None)
    }

    /// [`Self::hand_work`] whose answer comes to the caller, who ends the
    /// wait with [`Self::forget_answer`].
    pub fn hand_for_answer(
        &self,
        folder: &str,
        run: u64,
        file: &File,
        task: impl FnOnce(RequestId, u64) -> WorkerTask,
    ) -> Result<(RequestId, Receiver<WorkerToService>), String> {
        let (send, answer) = mpsc::channel();
        let id = self.hand_to(folder, run, file, task, Some(send))?;
        Ok((id, answer))
    }

    /// Nobody waits for the answer any more; the worker is told when it has
    /// not come yet.
    pub fn forget_answer(&self, folder: &str, id: RequestId) {
        if self.waiting().remove(&id).is_none() {
            return;
        }
        let entries = self.entries();
        if let Some(run) = entries.get(folder).and_then(|e| e.running.as_ref()) {
            let _ = run
                .queue
                .try_send(Out::Msg(ServiceToWorker::CancelTask { id }));
        }
    }

    /// Whether an answer is waited for that [`Self::hand_for_answer`] asked.
    pub fn answer_awaited(&self) -> bool {
        !self.waiting().is_empty()
    }

    fn waiting(&self) -> MutexGuard<'_, HashMap<RequestId, Sender<WorkerToService>>> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hand_to(
        &self,
        folder: &str,
        run: u64,
        file: &File,
        task: impl FnOnce(RequestId, u64) -> WorkerTask,
        answer_to: Option<Sender<WorkerToService>>,
    ) -> Result<RequestId, String> {
        let gone = || "the worker does not run".to_owned();
        let mut entries = self.entries();
        let run = entries
            .get_mut(folder)
            .filter(|e| self.run_for_work(e) == Some(run))
            .and_then(|e| e.running.as_mut())
            .ok_or_else(gone)?;
        let process = || run.process.lock().unwrap_or_else(PoisonError::into_inner);
        let number = process().hand(file)?;
        let id = self.id();
        if let Some(answer_to) = answer_to {
            self.waiting().insert(id, answer_to);
        }
        let task = task(id, number);
        let request = match task {
            WorkerTask::Ocr { .. } | WorkerTask::Text { .. } => Request::Text,
            WorkerTask::Tag { .. } => Request::Tags,
        };
        let sent = run.queue.try_send(Out::Msg(ServiceToWorker::Task(task)));
        if sent.is_err() {
            self.waiting().remove(&id);
            process().take_back(number);
            return Err("the plugin stopped responding".to_owned());
        }
        run.out.push((id, request));
        Ok(id)
    }

    /// The workers' answers about image work since the last call.
    pub fn take_results(&self) -> Vec<(String, WorkerToService)> {
        self.results
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect()
    }

    /// Waits until a new answer about work comes, up to `limit`. Those that
    /// nobody takes are not waited for again.
    pub fn await_result(&self, limit: Duration) {
        let results = self.results.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.result_came.wait_timeout_while(results, limit, |_| {
            !self.result_is_new.swap(false, Ordering::SeqCst)
        });
    }

    fn keep_result(&self, folder: &str, msg: WorkerToService) {
        let task = match &msg {
            WorkerToService::TextRead(done) => Some(done.task),
            WorkerToService::TaskFailed { id, .. } | WorkerToService::GivenBack { id, .. } => {
                Some(*id)
            }
            _ => None,
        };
        if let Some(waits) = task.and_then(|id| self.waiting().remove(&id)) {
            let _ = waits.send(msg);
            return;
        }
        let mut results = self.results.lock().unwrap_or_else(PoisonError::into_inner);
        if results.len() >= MAX_RESULTS {
            results.pop_front();
        }
        results.push_back((folder.to_owned(), msg));
        self.result_is_new.store(true, Ordering::SeqCst);
        self.result_came.notify_all();
    }

    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn id(&self) -> RequestId {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    /// Brings the plugins in step with the plugin files in the plugins
    /// folder: a new or changed file is unpacked and read, switched and
    /// set as `confs` say; a plugin whose file is gone is stopped and
    /// its copy removed. Gives the plugins that went.
    pub fn sync(&self, confs: &BTreeMap<String, PluginConf>, log: &crate::Log) -> Vec<String> {
        let _one_at_a_time = self.syncing.lock().unwrap_or_else(PoisonError::into_inner);
        // A folder that could not be read says nothing about its files.
        let Some(found) = plugin_files(&self.files, log) else {
            return Vec::new();
        };
        let mut gone = Vec::new();
        let mut changed = Vec::new();
        {
            let mut entries = self.entries();
            let known: Vec<String> = entries.keys().cloned().collect();
            for folder in known {
                if found.contains_key(&folder) {
                    continue;
                }
                if let Some(mut e) = entries.remove(&folder) {
                    stop(&mut e, &folder);
                    log.info(format!("plugin {}: its file is gone", e.name(&folder)));
                }
                gone.push(folder);
            }
            for (folder, (file, stamp)) in &found {
                let same = entries.get(folder).filter(|e| &e.stamp == stamp);
                let waited = match same.map(|e| e.again) {
                    None => None,
                    Some(Some((at, wait))) if at <= Instant::now() => Some(wait),
                    Some(_) => continue,
                };
                // It is out of the list while its file is unpacked.
                let was_known = match entries.remove(folder) {
                    Some(mut e) => {
                        stop(&mut e, folder);
                        waited.is_none()
                    }
                    None => false,
                };
                changed.push((
                    folder.clone(),
                    file.clone(),
                    stamp.clone(),
                    was_known,
                    waited,
                ));
            }
        }
        // Removing and unpacking take time, so the list is not held.
        for folder in &gone {
            let _ = self.forget_copy(folder);
        }
        self.remove_strays(&found);
        for (folder, file, stamp, was_known, waited) in changed {
            let name = file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let conf = confs.get(&folder);
            let mut entry = match self.unpacked(&folder, &file, &stamp) {
                // Told once: its next try may be seconds away.
                Err(NoCopy::ForNow(why)) => {
                    if waited.is_none() {
                        log.warn(format!("plugin file {name}: {why} It is tried again."));
                    }
                    self.waiting_entry(why, conf, waited)
                }
                Err(NoCopy::Faulty(why)) => {
                    log.warn(format!("plugin file {name}: {why}"));
                    self.entry(Err(why), conf)
                }
                Ok(d) => {
                    log.info(if was_known {
                        format!("plugin {}: its file changed", d.name)
                    } else {
                        format!("plugin {} found in {name}", d.name)
                    });
                    self.entry(Ok(d), conf)
                }
            };
            entry.file = name;
            entry.stamp = stamp;
            self.entries().insert(folder, entry);
        }
        gone
    }

    /// Removes every unpacked copy that belongs to no plugin file.
    fn remove_strays(&self, found: &BTreeMap<String, (PathBuf, String)>) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let is_stamp = path.extension().is_some_and(|e| e == "stamp");
            let ours = if path.is_dir() {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| found.contains_key(n))
            } else {
                is_stamp && found.contains_key(name)
            };
            if ours {
                continue;
            }
            // One that is held is tried again at the next look.
            let _ = if path.is_dir() {
                remove_dir(&path)
            } else {
                fs::remove_file(&path)
            };
        }
    }

    fn stamp_file(&self, folder: &str) -> PathBuf {
        self.dir.join(format!("{folder}.stamp"))
    }

    fn forget_copy(&self, folder: &str) -> io::Result<()> {
        let _ = fs::remove_file(self.stamp_file(folder));
        remove_dir_once_free(&self.dir.join(folder))
    }

    /// The plugin's description from its unpacked copy, which is made
    /// first unless it is there from this very file.
    fn unpacked(
        &self,
        folder: &str,
        file: &Path,
        stamp: &str,
    ) -> Result<PluginDescription, NoCopy> {
        let dir = self.dir.join(folder);
        let kept = fs::read_to_string(self.stamp_file(folder)).is_ok_and(|s| s == stamp);
        if !kept || !dir.is_dir() {
            let for_now = |what: &str, e: io::Error| NoCopy::ForNow(format!("{what}: {e}."));
            fs::create_dir_all(&self.dir)
                .map_err(|e| for_now("The plugins' folder could not be made", e))?;
            self.forget_copy(folder)
                .map_err(|e| for_now("The plugin's folder is still in use", e))?;
            plugin_file::unpack(file, &dir).map_err(NoCopy::Faulty)?;
            fs::write(self.stamp_file(folder), stamp)
                .map_err(|e| for_now("The plugin could not be unpacked", e))?;
        }
        read_description(&dir).map_err(NoCopy::Faulty)
    }

    /// The row of a plugin that cannot be unpacked for now, until its next
    /// try; `waited` is the wait before this one. It stays switched as the
    /// user set it.
    fn waiting_entry(
        &self,
        why: String,
        conf: Option<&PluginConf>,
        waited: Option<Duration>,
    ) -> Entry {
        let first = self.timing.restart_first;
        let wait = waited.map_or(first, |w| (w * 2).min(self.timing.restart_max));
        let mut entry = self.entry(Err(why.clone()), conf);
        entry.on = conf.is_some_and(|c| c.on);
        entry.state = if entry.on {
            entry.not_launched = clip(why, MAX_MESSAGE);
            PluginState::Starting
        } else {
            PluginState::Off
        };
        entry.again = Some((Instant::now() + wait, wait));
        entry
    }

    fn entry(&self, desc: Result<PluginDescription, String>, conf: Option<&PluginConf>) -> Entry {
        let on = desc.is_ok() && conf.is_some_and(|c| c.on);
        let values = match &desc {
            Ok(d) => values_of(d, conf),
            Err(_) => Vec::new(),
        };
        let state = match &desc {
            Err(why) => PluginState::CannotStart {
                reason: clip(why.clone(), MAX_MESSAGE),
            },
            Ok(_) if on => PluginState::Starting,
            Ok(_) => PluginState::Off,
        };
        Entry {
            desc,
            on,
            values,
            state,
            network_enforced: false,
            running: None,
            start_at: on.then(Instant::now),
            wait: self.timing.restart_first,
            stops: VecDeque::new(),
            card_off: None,
            card_look: Instant::now(),
            card_failed: String::new(),
            had_card: false,
            launch_wait: self.timing.restart_first,
            not_launched: String::new(),
            ended: None,
            pending: HashMap::new(),
            health: WorkerHealth::new(HealthConfig::default()).expect("default health settings"),
            hardware: None,
            file: String::new(),
            stamp: String::new(),
            again: None,
            reason: conf.map(|c| c.reason.clone()).unwrap_or_default(),
        }
    }

    /// Switches a plugin off because it cannot work, with the reason for
    /// its row.
    pub fn turn_off(&self, folder: &str, reason: &str) {
        let mut entries = self.entries();
        if let Some(e) = entries.get_mut(folder).filter(|e| e.on) {
            stop(e, folder);
            e.state = PluginState::TurnedOff {
                reason: clip(reason.to_owned(), MAX_MESSAGE),
            };
            e.start_at = None;
        }
    }

    /// Clears these reasons for being disabled, here and in the settings:
    /// they no longer hold.
    pub fn forget_reasons(&self, shared: &Shared, reasons: &[&str]) {
        let mut s = shared.settings();
        let mut changed = false;
        for conf in s.settings.plugins.values_mut() {
            if reasons.contains(&conf.reason.as_str()) {
                conf.reason.clear();
                changed = true;
            }
        }
        if changed && let Err(e) = s.save() {
            shared.log.error(format!("settings not saved: {e}"));
        }
        drop(s);
        for e in self.entries().values_mut() {
            if !e.on && reasons.contains(&e.reason.as_str()) {
                e.reason.clear();
                e.state = PluginState::Off;
            }
        }
    }

    /// For the status answer.
    pub fn status(&self) -> Vec<PluginStatus> {
        self.entries()
            .iter()
            .map(|(folder, e)| {
                let (name, version, kind, description, network, settings) = match &e.desc {
                    Ok(d) => (
                        d.name.clone(),
                        d.version.clone(),
                        d.kind,
                        d.description.clone(),
                        d.network,
                        d.settings
                            .iter()
                            .map(|s| PluginSetting {
                                key: s.key.clone(),
                                label: s.label.clone(),
                                kind: s.kind.clone(),
                                value: e
                                    .values
                                    .iter()
                                    .find(|v| v.key == s.key)
                                    .map_or_else(|| s.default.clone(), |v| v.value.clone()),
                            })
                            .collect(),
                    ),
                    // A file that is no plugin goes by its file's name.
                    Err(_) => (
                        e.file.clone(),
                        String::new(),
                        PluginKind::Search,
                        String::new(),
                        NetworkAccess::None,
                        Vec::new(),
                    ),
                };
                PluginStatus {
                    folder: folder.clone(),
                    name,
                    version,
                    kind,
                    description,
                    network,
                    // A plugin that does not run says what its next start
                    // would hold it to.
                    network_enforced: if e.running.is_some() {
                        e.network_enforced
                    } else {
                        self.rights == Rights::Restricted && crate::sys::network_enforced(network)
                    },
                    on: e.on,
                    reason: match &e.state {
                        PluginState::TurnedOff { reason } | PluginState::CannotStart { reason } => {
                            reason.clone()
                        }
                        _ if !e.on => e.reason.clone(),
                        _ => e.not_launched.clone(),
                    },
                    activity: String::new(),
                    file: e.file.clone(),
                    state: e.state.clone(),
                    settings,
                }
            })
            .collect()
    }

    /// Whether the path `p` lies in the plugins' own folders (case ignored
    /// on Windows).
    pub fn in_plugin_folders(&self, p: &str) -> bool {
        [&self.dir, &self.data_dir].iter().any(|d| {
            if cfg!(windows) {
                let p = p.to_lowercase();
                let d = d.to_string_lossy().to_lowercase();
                let d = d.trim_end_matches('\\');
                p == d || p.starts_with(&format!("{d}\\"))
            } else {
                Path::new(p).starts_with(d)
            }
        })
    }

    /// Sends a search to every search plugin that runs. `None` when none
    /// does.
    pub fn search(&self, text: &str) -> Option<PluginSearch> {
        if text.trim().is_empty() {
            return None;
        }
        let (reply, answers) = mpsc::channel();
        let mut asked = Vec::new();
        let now = Instant::now();
        let mut entries = self.entries();
        for (folder, e) in entries.iter_mut() {
            let is_search = matches!(&e.desc, Ok(d) if d.kind == PluginKind::Search);
            let name = e.name(folder);
            let Some(run) = e.running.as_mut().filter(|r| r.greeted) else {
                continue;
            };
            if !is_search || !e.on {
                continue;
            }
            let id = self.id();
            let msg = ServiceToWorker::Search {
                id,
                text: text.to_owned(),
                rows: MAX_PLUGIN_ROWS,
            };
            if run.queue.try_send(Out::Msg(msg)).is_err() {
                continue;
            }
            run.out.push((id, Request::Search));
            e.pending.insert(
                id,
                Pending {
                    reply: reply.clone(),
                    started: now,
                },
            );
            asked.push(Asked {
                folder: folder.clone(),
                name,
                id,
                first_by: now + self.timing.first_rows,
                all_by: now + self.timing.all_rows,
                got: false,
                sent: 0,
            });
        }
        unique_names(&mut asked);
        (!asked.is_empty()).then_some(PluginSearch { answers, asked })
    }

    /// The tray side gave up on a search: the plugin is told, and the time
    /// counts against it when it was late.
    pub fn cancel(&self, folder: &str, id: RequestId, late: bool) {
        let mut entries = self.entries();
        let Some(e) = entries.get_mut(folder) else {
            return;
        };
        if let Some(p) = e.pending.remove(&id) {
            if late {
                let _ = e.health.record_work(p.started.elapsed());
            }
            if let Some(run) = &e.running {
                let _ = run
                    .queue
                    .try_send(Out::Msg(ServiceToWorker::CancelTask { id }));
            }
        }
    }

    /// Stops every plugin (the service stops).
    pub fn stop_all(&self) {
        let mut entries = self.entries();
        for (folder, e) in entries.iter_mut() {
            stop(e, folder);
        }
    }
}

fn stop(e: &mut Entry, folder: &str) {
    if let Some(run) = e.running.take() {
        let _ = run.queue.try_send(Out::Msg(ServiceToWorker::Shutdown));
        // The writer ends with the queue; a plugin that does not end on its
        // own is ended.
        drop(run.queue);
        let mut p = run
            .process
            .into_inner()
            .unwrap_or_else(PoisonError::into_inner);
        thread::spawn(move || {
            thread::sleep(Duration::from_millis(500));
            p.kill();
        });
    }
    for (_, p) in e.pending.drain() {
        let _ = p.reply.send((folder.to_owned(), Answer::Over));
    }
}

fn values_of(d: &PluginDescription, conf: Option<&PluginConf>) -> Vec<Setting> {
    d.settings
        .iter()
        .map(|s| {
            let saved = conf
                .and_then(|c| c.values.get(&s.key))
                .and_then(value_of_toml)
                .filter(|v| s.kind.allows(v));
            Setting {
                key: s.key.clone(),
                value: saved.unwrap_or_else(|| s.default.clone()),
            }
        })
        .collect()
}

fn value_of_toml(v: &toml::Value) -> Option<SettingValue> {
    Some(match v {
        toml::Value::Boolean(b) => SettingValue::Bool(*b),
        toml::Value::Integer(i) => SettingValue::Int(*i),
        toml::Value::String(s) => SettingValue::Text(s.clone()),
        _ => return None,
    })
}

fn toml_of_value(v: &SettingValue) -> Option<toml::Value> {
    Some(match v {
        SettingValue::Bool(b) => toml::Value::Boolean(*b),
        SettingValue::Int(i) => toml::Value::Integer(*i),
        SettingValue::Text(s) => toml::Value::String(s.clone()),
        SettingValue::Float(_) | SettingValue::List(_) => return None,
    })
}

/// Characters in a plugin's folder name, at most: its Windows AppContainer
/// name, `CenterSearch.Plugin.<folder>`, may be 64 at most.
pub(crate) const MAX_FOLDER_NAME: usize = 44;

/// When plugins asked for one search share a display name, every one of
/// them is named "Name (folder)", so the window keeps each one's rows
/// apart. Folder names hold no brackets, so the last " (folder)" tells
/// each label's plugin, and no two labels can be the same.
fn unique_names(asked: &mut [Asked]) {
    let mut names: Vec<&str> = asked.iter().map(|a| a.name.as_str()).collect();
    names.sort_unstable();
    if !names.windows(2).any(|w| w[0] == w[1]) {
        return;
    }
    for a in asked.iter_mut() {
        // The folder is kept whole; the name gives way.
        let folder = format!(" ({})", a.folder);
        let name = clip(a.name.clone(), MAX_LABEL.saturating_sub(folder.len()));
        a.name = format!("{name}{folder}");
    }
}

/// A plugin's folder name: how requests and the settings name it.
pub(crate) fn folder_name_ok(f: &str) -> bool {
    !f.is_empty()
        && f.len() <= MAX_FOLDER_NAME
        && !f.starts_with('.')
        && !f.ends_with('.')
        && !f.to_ascii_lowercase().ends_with(".stamp")
        && !is_device_name(f)
        && f.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// True for a name Windows keeps for a device, such as `con` or `com1.x`.
fn is_device_name(f: &str) -> bool {
    let first = f.split('.').next().unwrap_or_default().to_ascii_lowercase();
    let numbered = |kind: &str| {
        first
            .strip_prefix(kind)
            .is_some_and(|n| n.len() == 1 && n != "0" && n.chars().all(|c| c.is_ascii_digit()))
    };
    matches!(first.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

/// The plugin files in the plugins folder: by the name each is known
/// by (its file name without the ending, in small letters), its path and
/// its size and time.
fn plugin_files(files: &Path, log: &crate::Log) -> Option<BTreeMap<String, (PathBuf, String)>> {
    let mut found = BTreeMap::new();
    let listed = match fs::read_dir(files) {
        Ok(listed) => listed,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Some(found),
        Err(e) => {
            log.error(format!("plugins folder not read: {e}"));
            return None;
        }
    };
    for entry in listed {
        let entry = entry.ok()?;
        let path = entry.path();
        let is_plugin = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(plugin_file::ENDING));
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let folder = stem.to_ascii_lowercase();
        if !is_plugin || !folder_name_ok(&folder) || found.len() >= MAX_PLUGINS {
            continue;
        }
        let meta = entry.metadata().ok()?;
        if !meta.is_file() {
            continue;
        }
        let time = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        found.insert(folder, (path, format!("{} {time}", meta.len())));
    }
    Some(found)
}

fn read_description(dir: &Path) -> Result<PluginDescription, String> {
    let path = dir.join(description::FILE_NAME);
    let meta = fs::symlink_metadata(&path).map_err(|_| {
        "Its plugin.toml is missing. Copy the plugin file to the plugins folder again.".to_owned()
    })?;
    if !meta.is_file() || meta.len() > description::MAX_FILE as u64 {
        return Err("plugin.toml is not a file of at most 256 KB.".into());
    }
    let text =
        fs::read_to_string(&path).map_err(|e| format!("Its plugin.toml could not be read: {e}. Copy the plugin file to the plugins folder again."))?;
    let d = description::parse(&text)?;
    if d.protocol != PLUGIN_PROTOCOL_VERSION {
        return Err(
            "It is made for another version of CenterSearch. Install the plugin file made for \
             this version."
                .into(),
        );
    }
    let there = |file: &str| fs::symlink_metadata(dir.join(file)).is_ok_and(|m| m.is_file());
    if !there(&d.program_file()) {
        return Err(format!(
            "Its program {} is missing from the plugin file. Copy the plugin file to the plugins folder again.",
            d.program_file()
        ));
    }
    if d.kind == PluginKind::Worker && d.network != NetworkAccess::None {
        return Err(crate::images::NO_NETWORK.into());
    }
    match d.models.iter().find(|model| !there(model)) {
        Some(model) => Err(format!(
            "Its model {model} is missing from the plugin file. Copy the plugin file to the plugins folder again."
        )),
        None => Ok(d),
    }
}

/// The plugins thread: starts, pings, cuts off and restarts.
pub(crate) fn run(shared: &Shared) {
    let plugins = &shared.plugins;
    let (tx, events) = mpsc::sync_channel(EVENTS);
    *plugins
        .events
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = Some(tx);
    while !shared.stopping.load(Ordering::SeqCst) {
        // A plugin that never stops sending does not keep the rest waiting.
        let next_look = Instant::now() + TICK;
        while let Some(left) = next_look.checked_duration_since(Instant::now()) {
            match events.recv_timeout(left) {
                Ok(ev) => event(shared, ev),
                Err(_) => break,
            }
        }
        look(shared);
    }
    *plugins
        .events
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = None;
    plugins.stop_all();
}

fn events_sender(plugins: &Plugins) -> Option<SyncSender<Event>> {
    plugins
        .events
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Starts what is due, pings, and ends what stood still.
fn look(shared: &Shared) {
    let plugins = &shared.plugins;
    let t = &plugins.timing;
    let now = Instant::now();
    let due = {
        let mut synced = plugins
            .synced
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let due = synced.is_none_or(|at| now.duration_since(at) >= SYNC_EVERY);
        if due {
            *synced = Some(now);
        }
        due
    };
    if due {
        let confs = shared.settings().settings.plugins.clone();
        let gone = plugins.sync(&confs, &shared.log);
        for folder in &gone {
            if plugins.rights == Rights::Restricted {
                crate::sys::forget_plugin(folder);
            }
            let _ = remove_dir(&plugins.data_dir.join(folder));
        }
        // Settings of a plugin whose file is not there go with it.
        let known: Vec<String> = plugins.entries().keys().cloned().collect();
        {
            let mut s = shared.settings();
            let before = s.settings.plugins.len();
            s.settings
                .plugins
                .retain(|folder, _| known.contains(folder));
            if s.settings.plugins.len() != before
                && s.is_writable()
                && let Err(e) = s.save()
            {
                shared.log.error(format!("settings not saved: {e}"));
            }
        }
    }
    switch_off_what_cannot_run(shared);
    let mut to_start = Vec::new();
    let mut to_move = Vec::new();
    let gap = {
        let mut looked = plugins
            .looked
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        now.duration_since(std::mem::replace(&mut *looked, now))
    };
    // A page that is read for the user is read to its end first.
    let awaited = plugins.answer_awaited();
    {
        let mut entries = plugins.entries();
        for (folder, e) in entries.iter_mut() {
            if !e.on || e.desc.is_err() {
                continue;
            }
            if e.stands_still(gap, t.hung_minute) {
                hung(shared, folder, e, now);
            }
            if e.card_back(now) {
                send_settings(plugins, e);
            }
            if !awaited && e.card_due(now) {
                to_move.push(folder.clone());
            }
            match &mut e.running {
                None => {
                    if e.start_at.is_some_and(|at| at <= now) {
                        e.start_at = None;
                        to_start.push(folder.clone());
                    }
                }
                Some(run) => {
                    // One whose own code failed ends at the next message.
                    if run.greeted
                        && run.ping.is_none()
                        && now.duration_since(run.last_ping) >= t.ping_every
                    {
                        let id = plugins.next_id.fetch_add(1, Ordering::Relaxed);
                        let ping = Out::Msg(ServiceToWorker::Ping { id });
                        run.ping = run.queue.try_send(ping).is_ok().then_some(id);
                        run.last_ping = now;
                    }
                }
            }
        }
    }
    for folder in to_start {
        start(shared, &folder, Start::Anew);
    }
    for folder in to_move {
        start(shared, &folder, Start::WithCard);
    }
}

/// A plugin stood still: it is ended and started again at once. That is no
/// crash, and never disables it. With the GPU or the NPU it does not count
/// against the file: that is tried again without them.
fn hung(shared: &Shared, folder: &str, e: &mut Entry, now: Instant) {
    let Some(run) = e.running.as_ref() else {
        return;
    };
    let ended = (run.run, End::Hung);
    let minutes = run.still.as_secs() / 60;
    if e.on_card() {
        e.card_off = Some(now + CARD_AGAIN);
    } else {
        e.ended = Some(ended);
    }
    shared.log.warn(format!(
        "plugin {} stood still for {minutes} minutes; started again",
        e.name(folder)
    ));
    stop(e, folder);
    e.state = PluginState::Restarting;
    e.start_at = Some(now);
}

/// A plugin that cannot run is disabled, and that is saved with the
/// reason, so its row says why after a restart too.
fn switch_off_what_cannot_run(shared: &Shared) {
    let mut off = Vec::new();
    for (folder, e) in shared.plugins.entries().iter_mut() {
        if !e.on {
            continue;
        }
        if let PluginState::TurnedOff { reason } | PluginState::CannotStart { reason } = &e.state {
            e.on = false;
            e.reason = reason.clone();
            off.push((folder.clone(), reason.clone()));
        }
    }
    if off.is_empty() {
        return;
    }
    let mut s = shared.settings();
    for (folder, reason) in off {
        let conf = s.settings.plugins.entry(folder).or_default();
        conf.on = false;
        conf.reason = reason;
    }
    if s.is_writable()
        && let Err(e) = s.save()
    {
        shared.log.error(format!("settings not saved: {e}"));
    }
}

/// Sends a plugin its settings when it runs.
fn send_settings(plugins: &Plugins, e: &mut Entry) {
    let values = e.values_sent();
    let Some(r) = e.running.as_mut().filter(|r| r.greeted) else {
        return;
    };
    let id = plugins.id();
    let msg = Out::Msg(ServiceToWorker::Settings { id, values });
    if r.queue.try_send(msg).is_ok() {
        r.settings_id = Some(id);
        r.out.push((id, Request::Settings));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Start {
    /// It does not run.
    Anew,
    /// It runs without the GPU and the NPU: one with them takes its place,
    /// when it can be started.
    WithCard,
}

fn start(shared: &Shared, folder: &str, how: Start) {
    let plugins = &shared.plugins;
    let Some(events) = events_sender(plugins) else {
        return;
    };
    let (program, network, name, worker, card) = {
        let entries = plugins.entries();
        let Some((Ok(d), values)) = entries.get(folder).map(|e| (&e.desc, e.values_now())) else {
            return;
        };
        let card = match how {
            Start::WithCard => Card::Required,
            Start::Anew if wants_card(&values) => Card::Preferred,
            Start::Anew => Card::Unused,
        };
        (
            plugins.dir.join(folder).join(d.program_file()),
            d.network,
            d.name.clone(),
            d.kind == PluginKind::Worker,
            card,
        )
    };
    // A plugin has no place to write to: it starts in a folder that is
    // made empty and that it may only read.
    let data_dir = plugins.data_dir.join(folder);
    let made = match how {
        Start::Anew => remove_dir_once_free(&data_dir).and_then(|()| fs::create_dir_all(&data_dir)),
        // The one that runs is in it.
        Start::WithCard => Ok(()),
    };
    let launched = made
        .map_err(|e| format!("The folder it starts in could not be made: {e}"))
        .and_then(|()| {
            let spec = LaunchSpec {
                worker,
                card,
                folder,
                program: &program,
                plugin_dir: &plugins.dir.join(folder),
                data_dir: &data_dir,
                network,
            };
            launch(plugins.rights, &spec)
        });
    let mut entries = plugins.entries();
    // Turned off, removed or started otherwise while it was launched: the
    // new process goes.
    let wanted = |e: &Entry| match how {
        Start::Anew => e.on && e.running.is_none(),
        Start::WithCard => {
            let closed = e.running.as_ref().is_some_and(|r| r.card_closed);
            e.on && closed && wants_card(&e.values_now())
        }
    };
    let e = match (entries.get_mut(folder), launched) {
        (Some(e), Ok(l)) if wanted(e) => Ok((e, l)),
        (_, Ok(mut l)) => {
            l.process.kill();
            return;
        }
        (Some(e), Err(why)) => Err((e, why)),
        (None, Err(_)) => return,
    };
    let (e, mut l) = match e {
        Ok(el) => el,
        Err((e, why)) if how == Start::WithCard => {
            let now = Instant::now();
            if why == NOT_SIGNED_IN {
                e.card_look = now + SIGN_IN_WAIT;
                return;
            }
            e.card_look = now + CARD_AGAIN;
            if e.card_failed != why {
                shared.log.warn(format!(
                    "plugin {name}: not started with the GPU or NPU: {why}"
                ));
                e.card_failed = why;
            }
            return;
        }
        Err((e, why)) => {
            // As while a folder is still in use: it may work later.
            let wait = e.not_started(&why, plugins.timing.restart_max);
            shared
                .log
                .warn(format!("plugin {name}: {why}; tried again in {wait:?}"));
            return;
        }
    };
    // The work of the one that runs goes to the new one, and is no failed
    // try.
    stop(e, folder);
    if l.card_closed {
        // What ended with the user's session did not crash.
        if e.had_card {
            e.stops.clear();
        }
        e.card_look = Instant::now() + SIGN_IN_WAIT;
    } else {
        e.card_failed.clear();
    }
    e.had_card = !l.card_closed;
    let run = plugins.next_run.fetch_add(1, Ordering::Relaxed);
    let worker = matches!(&e.desc, Ok(d) if d.kind == PluginKind::Worker);
    let (queue, outgoing) = mpsc::sync_channel::<Out>(QUEUE);
    let mut input = l.input;
    let writer_events = events.clone();
    let writer_folder = folder.to_owned();
    let _ = thread::Builder::new()
        .name("plugin-writer".into())
        .spawn(move || {
            for out in outgoing {
                let r = match &out {
                    Out::Reply(r) => frame::write_frame(&mut input, r),
                    Out::Msg(m) => frame::write_frame(&mut input, m),
                };
                if r.and_then(|()| input.flush().map_err(ProtocolError::from))
                    .is_err()
                {
                    let _ = writer_events.send(Event::Ended {
                        folder: writer_folder,
                        run,
                        why: "it closed its input".into(),
                    });
                    return;
                }
            }
        });
    let mut output = l.output;
    let reader_folder = folder.to_owned();
    let reader_events = events.clone();
    let _ = thread::Builder::new()
        .name("plugin-reader".into())
        .spawn(move || read_plugin(&mut output, &reader_folder, run, &reader_events));
    let errors = l.errors;
    let _ = thread::Builder::new()
        .name("plugin-errors".into())
        .spawn(move || pass_errors(errors, &name, worker, &events));
    let now = Instant::now();
    e.network_enforced = l.network_enforced;
    e.state = PluginState::Starting;
    e.running = Some(Running {
        run,
        queue,
        process: Mutex::new(std::mem::replace(&mut l.process, Box::new(Gone))),
        greeted: false,
        settings_id: None,
        ping: None,
        last_ping: now,
        out: Vec::new(),
        still: Duration::ZERO,
        steps: 0,
        gave_back: false,
        card_closed: l.card_closed,
    });
}

struct Gone;

impl Process for Gone {
    fn kill(&mut self) {}

    fn hand(&mut self, _file: &File) -> Result<u64, String> {
        Err("the worker does not run".into())
    }
}

fn read_plugin(
    output: &mut Box<dyn Read + Send>,
    folder: &str,
    run: u64,
    events: &SyncSender<Event>,
) {
    let hello = frame::read_frame::<_, Hello>(output).map_err(|e| e.to_string());
    let greeted = hello.is_ok();
    if events
        .send(Event::Hello {
            folder: folder.to_owned(),
            run,
            hello,
        })
        .is_err()
        || !greeted
    {
        return;
    }
    let why = loop {
        match frame::read_frame::<_, WorkerToService>(output) {
            Ok(msg) => {
                if events
                    .send(Event::Message {
                        folder: folder.to_owned(),
                        run,
                        msg,
                    })
                    .is_err()
                {
                    return;
                }
            }
            Err(ProtocolError::Closed) => break "it ended".to_owned(),
            Err(e @ (ProtocolError::Io(_) | ProtocolError::Truncated)) => {
                break format!("it ended ({e})");
            }
            Err(e) => break format!("it sent an answer CenterSearch cannot use ({e})"),
        }
    };
    let _ = events.send(Event::Ended {
        folder: folder.to_owned(),
        run,
        why,
    });
}

/// Passes a plugin's error output to the log, a line at a time, at most
/// [`ERROR_BYTES_PER_MINUTE`] a minute. A worker's lines may hold what it
/// read from an image: they are counted and left out.
fn pass_errors(errors: Box<dyn Read + Send>, name: &str, worker: bool, events: &SyncSender<Event>) {
    let log = |line: String| events.send(Event::Log(line)).is_ok();
    let mut lines = BufReader::new(errors);
    let mut minute = Instant::now();
    let mut bytes = 0usize;
    let mut skipped = 0usize;
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match lines
            .by_ref()
            .take(MAX_MESSAGE as u64)
            .read_until(b'\n', &mut buf)
        {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if minute.elapsed() >= Duration::from_secs(60) {
                    if skipped > 0 {
                        log(format!(
                            "plugin {name}: {skipped} bytes of error output left out"
                        ));
                    }
                    minute = Instant::now();
                    bytes = 0;
                    skipped = 0;
                }
                if worker || bytes + n > ERROR_BYTES_PER_MINUTE {
                    skipped += n;
                    continue;
                }
                bytes += n;
                let line = String::from_utf8_lossy(&buf);
                let line = line.trim_end();
                if !line.is_empty() && !log(format!("plugin {name}: {line}")) {
                    break;
                }
            }
        }
    }
}

fn event(shared: &Shared, ev: Event) {
    let plugins = &shared.plugins;
    match ev {
        Event::Hello { folder, run, hello } => {
            let mut entries = plugins.entries();
            let Some(e) = entries.get_mut(&folder) else {
                return;
            };
            let name = e.name(&folder);
            let values = e.values_sent();
            let Some(r) = e.running.as_mut().filter(|r| r.run == run) else {
                return;
            };
            let hello = match hello {
                Ok(h) => h,
                Err(why) => {
                    drop(entries);
                    stopped(
                        shared,
                        &folder,
                        run,
                        &format!("it did not answer at its start ({why})"),
                    );
                    return;
                }
            };
            if let Err(refusal) = check_plugin_hello(&hello) {
                let reason = refusal.user_message(&name);
                let _ = r.queue.try_send(Out::Reply(HelloReply::Refused(refusal)));
                shared.log.warn(format!("plugin {name} refused: {reason}"));
                stop(e, &folder);
                e.state = PluginState::CannotStart { reason };
                return;
            }
            let id = plugins.next_id.fetch_add(1, Ordering::Relaxed);
            let sent = r.queue.try_send(Out::Reply(HelloReply::Accepted)).is_ok()
                && r.queue
                    .try_send(Out::Msg(ServiceToWorker::Settings { id, values }))
                    .is_ok();
            if !sent {
                drop(entries);
                stopped(shared, &folder, run, "it stopped responding");
                return;
            }
            r.greeted = true;
            r.still = Duration::ZERO;
            r.settings_id = Some(id);
            r.out.push((id, Request::Settings));
            r.last_ping = Instant::now();
            e.launch_wait = plugins.timing.restart_first;
            e.not_launched.clear();
            e.state = PluginState::Running;
            shared.log.info(format!("plugin {name} started"));
        }
        Event::Message { folder, run, msg } => {
            match message(plugins, &shared.log, &folder, run, msg) {
                Ok(None) => {}
                Ok(Some(notice)) => shared.broadcast(&notice),
                Err(why) => stopped(shared, &folder, run, &why),
            }
        }
        Event::Ended { folder, run, why } => stopped(shared, &folder, run, &why),
        Event::Log(line) => shared.log.warn(line),
    }
}

const NOT_ASKED: &str = "it sent work results nobody asked for";

/// One message from a plugin; gives what the windows are told of it. An error
/// stops the plugin.
fn message(
    plugins: &Plugins,
    log: &crate::Log,
    folder: &str,
    run: u64,
    msg: WorkerToService,
) -> Result<Option<Notice>, String> {
    let mut entries = plugins.entries();
    let Some(e) = entries.get_mut(folder) else {
        return Ok(None);
    };
    let name = e.name(folder);
    let Some(r) = e.running.as_mut().filter(|r| r.run == run) else {
        return Ok(None);
    };
    let worker = matches!(&e.desc, Ok(d) if d.kind == PluginKind::Worker);
    if !r.takes(&msg)? {
        return match msg {
            WorkerToService::SettingsApplied { .. }
            | WorkerToService::SearchRows { .. }
            | WorkerToService::TaskFailed { .. } => Ok(None),
            _ if !worker => Err(NOT_ASKED.into()),
            // It goes no further, whatever it was at.
            WorkerToService::GivenBack { reason, .. } => Err(reason),
            _ => Ok(None),
        };
    }
    match msg {
        WorkerToService::Pong { id } => {
            if r.ping == Some(id) {
                r.ping = None;
            }
        }
        WorkerToService::Progress => {}
        WorkerToService::SettingsApplied { id } => {
            if r.settings_id == Some(id) {
                r.settings_id = None;
            }
        }
        WorkerToService::TaskFailed { id, reason } => {
            if r.settings_id == Some(id) {
                // With settings it refused it cannot work.
                log.warn(format!("plugin {name} did not take its settings: {reason}"));
                stop(e, folder);
                e.state = PluginState::TurnedOff {
                    reason: clip(reason, MAX_MESSAGE),
                };
                e.start_at = None;
            } else if let Some(p) = e.pending.remove(&id) {
                log.warn(format!("plugin {name}: a search failed: {reason}"));
                let _ = p.reply.send((folder.to_owned(), Answer::Over));
            } else if worker {
                drop(entries);
                plugins.keep_result(folder, WorkerToService::TaskFailed { id, reason });
            }
        }
        WorkerToService::Hardware(hardware) => e.hardware = Some(hardware),
        msg @ (WorkerToService::TextRead(_)
        | WorkerToService::Tagged(_)
        | WorkerToService::ModelLoaded { .. }
        | WorkerToService::ModelRefused { .. }
        | WorkerToService::GivenBack { .. }) => {
            let back = match &msg {
                WorkerToService::GivenBack { reason, .. } => Some(reason.clone()),
                _ => None,
            };
            r.gave_back = back.is_some();
            // It works: stops on single files do not add up.
            if matches!(
                msg,
                WorkerToService::TextRead(_) | WorkerToService::Tagged(_)
            ) {
                e.stops.clear();
            }
            drop(entries);
            plugins.keep_result(folder, msg);
            if let Some(why) = back {
                return Err(why);
            }
        }
        WorkerToService::SearchRows { id, rows, done } => {
            if let Some(p) = e.pending.get(&id) {
                let _ = p
                    .reply
                    .send((folder.to_owned(), Answer::Rows { rows, done }));
                if done {
                    let took = p.started.elapsed();
                    e.pending.remove(&id);
                    return Ok(e.health.record_work(took).map(|change| match change {
                        FlagChange::Cleared => Notice::WorkerRecovered { worker: name },
                        FlagChange::Raised {
                            now_per_min,
                            normal_per_min,
                        } => Notice::WorkerSlow {
                            worker: name,
                            now_per_min,
                            normal_per_min,
                        },
                    }));
                }
            }
        }
    }
    Ok(None)
}

/// A plugin stopped or was found broken: ended, and started again after a
/// wait, or turned off after too many stops.
fn stopped(shared: &Shared, folder: &str, run: u64, why: &str) {
    let plugins = &shared.plugins;
    let t = &plugins.timing;
    let mut entries = plugins.entries();
    let Some(e) = entries.get_mut(folder) else {
        return;
    };
    let Some(running) = e.running.as_ref().filter(|r| r.run == run) else {
        return;
    };
    // With the GPU or the NPU it may not be the file's fault: that is tried
    // again without them.
    if !running.gave_back && !e.on_card() {
        e.ended = Some((run, End::Crashed));
    }
    let name = e.name(folder);
    let now = Instant::now();
    let after = e.count_stop(now, t);
    stop(e, folder);
    if after == After::Off {
        let reason = clip(
            format!(
                "It stopped {} times within {} minutes, the last time because {why}. \
                 Enable it to try again.",
                e.stops.len(),
                t.crash_window.as_secs().div_ceil(60).max(1)
            ),
            MAX_MESSAGE,
        );
        shared
            .log
            .error(format!("plugin {name} turned off: {reason}"));
        e.state = PluginState::TurnedOff {
            reason: reason.clone(),
        };
        e.start_at = None;
        drop(entries);
        shared.broadcast(&Notice::WorkerDisabled {
            worker: clip(name, MAX_LABEL),
            reason,
        });
        return;
    }
    let how = match after {
        After::WithoutCard => " without the GPU and NPU",
        _ => "",
    };
    shared.log.warn(format!(
        "plugin {name} stopped ({why}); started again{how} in {:?}",
        e.wait
    ));
    e.state = PluginState::Restarting;
    e.start_at = Some(now + e.wait);
    e.wait = (e.wait * 2).min(t.restart_max);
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

// ---------------------------------------------------------------------------
// Requests from the tray app
// ---------------------------------------------------------------------------

/// Turns a plugin on or off; saved in the settings.
pub(crate) fn set_on(shared: &Shared, folder: &str, on: bool) -> Result<(), String> {
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        match shared.plugins.entries().get(folder).map(|e| &e.desc) {
            None => return Err(NO_SUCH.into()),
            Some(Err(why)) => return Err(why.clone()),
            // Nothing is read before a password or a key file protects
            // what is kept.
            Some(Ok(d))
                if on
                    && d.kind == PluginKind::Worker
                    && crate::images::protection_of(&s.settings.images.protection)
                        == core_protocol::images::Protection::None =>
            {
                return Err(crate::images::NOT_PROTECTED.into());
            }
            Some(Ok(_)) => {}
        }
        s.change(|s| {
            let conf = s.plugins.entry(folder.to_owned()).or_default();
            conf.on = on;
            conf.reason.clear();
        })
        .map_err(|e| format!("The setting could not be saved: {e}. Check the free space on its drive, then try again."))?;
    }
    let mut entries = shared.plugins.entries();
    let Some(e) = entries.get_mut(folder) else {
        return Err(NO_SUCH.into());
    };
    if let Err(why) = &e.desc {
        return Err(why.clone());
    }
    let name = e.name(folder);
    e.on = on;
    e.reason.clear();
    if on {
        stop(e, folder);
        e.stops.clear();
        e.card_off = None;
        e.wait = shared.plugins.timing.restart_first;
        e.launch_wait = shared.plugins.timing.restart_first;
        e.not_launched.clear();
        e.health.reset();
        e.state = PluginState::Starting;
        e.start_at = Some(Instant::now());
        shared.log.info(format!("plugin {name} turned on"));
    } else {
        stop(e, folder);
        e.state = PluginState::Off;
        e.start_at = None;
        shared.log.info(format!("plugin {name} turned off"));
    }
    Ok(())
}

/// Sets one of a plugin's settings; saved, and sent to it when it runs.
pub(crate) fn set_setting(shared: &Shared, folder: &str, setting: &Setting) -> Result<(), String> {
    let spec = {
        let entries = shared.plugins.entries();
        let Some(e) = entries.get(folder) else {
            return Err(NO_SUCH.into());
        };
        let d = e.desc.as_ref().map_err(Clone::clone)?;
        d.setting(&setting.key)
            .cloned()
            .ok_or_else(|| format!("{} has no setting {}.", d.name, setting.key))?
    };
    if !spec.kind.allows(&setting.value) {
        return Err(format!("That is not a value {} takes.", spec.label));
    }
    let Some(saved) = toml_of_value(&setting.value) else {
        return Err(format!("That is not a value {} takes.", spec.label));
    };
    {
        let mut s = shared.settings();
        if !s.is_writable() {
            return Err(s.not_writable());
        }
        s.change(|s| {
            let conf = s.plugins.entry(folder.to_owned()).or_default();
            conf.values.insert(setting.key.clone(), saved);
        })
        .map_err(|e| format!("The setting could not be saved: {e}. Check the free space on its drive, then try again."))?;
    }
    let mut entries = shared.plugins.entries();
    let Some(e) = entries.get_mut(folder) else {
        return Err(NO_SUCH.into());
    };
    match e.values.iter_mut().find(|v| v.key == setting.key) {
        Some(v) => v.value = setting.value.clone(),
        None => e.values.push(setting.clone()),
    }
    if is_card(setting) {
        e.card_off = None;
    }
    send_settings(&shared.plugins, e);
    Ok(())
}

/// Sets the plugins that do not index the source `v`. What they stored from
/// it is deleted.
pub(crate) fn set_without(shared: &Shared, v: VolumeId, plugins: &[String]) -> Result<(), String> {
    let workers: Vec<String> = shared
        .plugins
        .workers()
        .into_iter()
        .map(|w| w.folder)
        .collect();
    let mut s = shared.settings();
    if !s.is_writable() {
        return Err(s.not_writable());
    }
    let before = s.settings.clone();
    let Some(source) = before.sources.iter().find(|x| x.volume == v.0) else {
        return Err(UNKNOWN.into());
    };
    let was = &source.without_plugins;
    let mut without: Vec<String> = Vec::new();
    for plugin in plugins {
        // One no longer installed stays in the list.
        if !workers.contains(plugin) && !was.contains(plugin) {
            return Err("This plugin works on no files.".into());
        }
        if !without.contains(plugin) {
            without.push(plugin.clone());
        }
    }
    let added = without.iter().filter(|p| !was.contains(p));
    let added: Vec<String> = added.cloned().collect();
    take_plugins(&mut s.settings, v.0, &without);
    if s.settings == before {
        return Ok(());
    }
    if let Err(e) = crate::drives::save(shared, &s) {
        s.settings = before;
        return Err(e);
    }
    drop(s);
    if added.is_empty() {
        shared.images.want_pass();
    } else {
        let place = source.place.clone();
        shared.images.place_changed(Place::NotRead(place, added));
    }
    Ok(())
}

/// Puts `without` in the place of the excluded plugins of a source in the
/// settings (not yet saved). A source that is to take its place has a changed
/// plugin excluded when all it takes the place of have.
fn take_plugins(settings: &mut Settings, volume: u32, without: &[String]) {
    let Some(at) = settings.sources.iter().position(|x| x.volume == volume) else {
        return;
    };
    let was = std::mem::replace(&mut settings.sources[at].without_plugins, without.to_vec());
    let changed = |p: &&String| was.contains(p) != without.contains(p);
    let changed: Vec<&String> = was.iter().chain(without).filter(changed).collect();
    let have = settings.sources.clone();
    for x in &mut settings.sources {
        if !x.replaces.contains(&volume) {
            continue;
        }
        let replaced: Vec<_> = have
            .iter()
            .filter(|o| x.replaces.contains(&o.volume))
            .collect();
        for &plugin in &changed {
            x.without_plugins.retain(|p| p != plugin);
            if replaced.iter().all(|o| o.without_plugins.contains(plugin)) {
                x.without_plugins.push(plugin.clone());
            }
        }
    }
}

/// Removes a plugin's folder. A program that was just stopped is ended
/// half a second later and holds its folders until then, so this waits
/// up to three seconds for them.
fn remove_dir_once_free(dir: &Path) -> io::Result<()> {
    let mut tries = 0;
    loop {
        match remove_dir(dir) {
            Err(_) if tries < 30 => {
                tries += 1;
                thread::sleep(Duration::from_millis(100));
            }
            r => return r,
        }
    }
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

const NO_SUCH: &str = "That plugin is no longer installed.";

/// Answers for one tray search, as the tray connection collects them.
pub(crate) struct Collect {
    pub search: PluginSearch,
}

/// What a tray connection does with what arrived.
pub(crate) enum Collected {
    Rows {
        name: String,
        rows: Vec<PluginRow>,
        first: u32,
    },
    Done {
        name: String,
    },
}

impl Collect {
    /// What arrived and what ran out of time; plugins cut off are told.
    pub fn poll(&mut self, plugins: &Plugins) -> Vec<Collected> {
        let mut out = Vec::new();
        while let Ok((folder, answer)) = self.search.answers.try_recv() {
            let Some(i) = self.search.asked.iter().position(|a| a.folder == folder) else {
                continue;
            };
            match answer {
                Answer::Rows { mut rows, done } => {
                    let a = &mut self.search.asked[i];
                    a.got = true;
                    rows.truncate((MAX_PLUGIN_ROWS - a.sent) as usize);
                    let first = a.sent;
                    a.sent += rows.len() as u32;
                    if !rows.is_empty() {
                        out.push(Collected::Rows {
                            name: a.name.clone(),
                            rows,
                            first,
                        });
                    }
                    if done {
                        let a = self.search.asked.remove(i);
                        out.push(Collected::Done { name: a.name });
                    }
                }
                Answer::Over => {
                    let a = self.search.asked.remove(i);
                    out.push(Collected::Done { name: a.name });
                }
            }
        }
        let now = Instant::now();
        let mut i = 0;
        while i < self.search.asked.len() {
            let a = &self.search.asked[i];
            if (!a.got && now >= a.first_by) || now >= a.all_by {
                let a = self.search.asked.remove(i);
                plugins.cancel(&a.folder, a.id, true);
                out.push(Collected::Done { name: a.name });
            } else {
                i += 1;
            }
        }
        out
    }

    pub fn is_over(&self) -> bool {
        self.search.asked.is_empty()
    }

    /// The tray app moved on: every plugin still at it is told.
    pub fn cancel(self, plugins: &Plugins) {
        for a in self.search.asked {
            plugins.cancel(&a.folder, a.id, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_plugin_is_known_by_a_plain_name() {
        for name in ["ocr", "my-plugin_2", "a.b"] {
            assert!(folder_name_ok(name), "{name}");
        }
        // Names Windows folds onto another, and the stamp beside a copy.
        for name in [
            "", ".a", "a.", "a..", "x.stamp", "X.STAMP", "con", "nul.x", "com1", "lpt9", "a b",
            "a/b",
        ] {
            assert!(!folder_name_ok(name), "{name}");
        }
        assert!(folder_name_ok("com0") && folder_name_ok("command") && folder_name_ok("console"));
        assert!(!folder_name_ok(&"a".repeat(MAX_FOLDER_NAME + 1)));
    }

    #[test]
    fn a_plugins_folder_that_cannot_be_read_says_nothing() {
        let dir = std::env::temp_dir().join(format!("cs-plugin-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log = crate::Log::nowhere();
        // No folder: no plugins.
        assert_eq!(plugin_files(&dir.join("none"), &log), Some(BTreeMap::new()));
        // Something that is no folder cannot be read: nothing is known.
        fs::write(dir.join("file"), b"x").unwrap();
        assert_eq!(plugin_files(&dir.join("file"), &log), None);
        fs::write(dir.join("Ocr.CSPlugin"), b"x").unwrap();
        fs::write(dir.join("notes.txt"), b"x").unwrap();
        fs::write(dir.join("x.stamp.csplugin"), b"x").unwrap();
        let found = plugin_files(&dir, &log).unwrap();
        assert_eq!(found.keys().collect::<Vec<_>>(), ["ocr"]);
        fs::remove_dir_all(dir).unwrap();
    }

    /// A program that only notes the numbers of the files it has.
    #[derive(Clone, Default)]
    struct Holds(std::sync::Arc<Mutex<Vec<u64>>>);

    impl Process for Holds {
        fn kill(&mut self) {}
        fn hand(&mut self, _file: &File) -> Result<u64, String> {
            let mut files = self.0.lock().unwrap();
            let number = files.len() as u64 + 1;
            files.push(number);
            Ok(number)
        }
        fn take_back(&mut self, number: u64) {
            self.0.lock().unwrap().retain(|n| *n != number);
        }
    }

    /// The worker "w" in its first run, with room for one message.
    fn with_worker() -> (Plugins, Holds, Receiver<Out>) {
        let none = Path::new("none");
        let plugins = Plugins::new(none, none, Rights::AsService, PluginTiming::default());
        let manifest =
            MANIFEST.replace("\"search\"", "\"worker\"") + "tasks = [\"ocr\"]\nmodels = [\"m\"]\n";
        let mut e = running(&[], false);
        e.desc = Ok(description::parse(&manifest).unwrap());
        let (queue, told) = mpsc::sync_channel(1);
        let holds = Holds::default();
        let run = e.running.as_mut().unwrap();
        run.queue = queue;
        run.process = Mutex::new(Box::new(holds.clone()));
        plugins.entries().insert("w".into(), e);
        (plugins, holds, told)
    }

    fn ocr(id: RequestId, file: u64) -> WorkerTask {
        WorkerTask::Ocr {
            id,
            image: 1,
            file,
            extension: "png".into(),
        }
    }

    fn a_file() -> File {
        File::open(std::env::current_exe().unwrap()).unwrap()
    }

    #[test]
    fn a_file_whose_task_cannot_be_sent_is_closed_in_the_plugin() {
        let (plugins, holds, told) = with_worker();
        assert!(plugins.hand_work("w", 1, &a_file(), ocr).is_ok());
        assert!(plugins.hand_work("w", 1, &a_file(), ocr).is_err(), "full");
        assert_eq!(*holds.0.lock().unwrap(), [1], "only the one with a task");
        drop(told);
        assert!(plugins.hand_for_answer("w", 1, &a_file(), ocr).is_err());
        assert_eq!(*holds.0.lock().unwrap(), [1]);
        assert!(!plugins.answer_awaited());
    }

    #[test]
    fn files_and_models_go_only_to_the_run_they_are_meant_for() {
        let (plugins, holds, told) = with_worker();
        let refused = |run: u64| {
            assert!(plugins.hand_work("w", run, &a_file(), ocr).is_err());
            assert!(plugins.hand_for_answer("w", run, &a_file(), ocr).is_err());
            assert!(
                plugins
                    .load_model("w", run, WorkKind::Ocr, "m".into())
                    .is_none()
            );
        };
        refused(2);
        // Not one that is off, or has not said that it is ready.
        plugins.entries().get_mut("w").unwrap().on = false;
        refused(1);
        let greeted = |on: bool| {
            let mut entries = plugins.entries();
            let e = entries.get_mut("w").unwrap();
            e.on = true;
            e.running.as_mut().unwrap().greeted = on;
        };
        greeted(false);
        refused(1);
        assert!(holds.0.lock().unwrap().is_empty() && told.try_recv().is_err());
        greeted(true);
        assert!(plugins.hand_work("w", 1, &a_file(), ocr).is_ok());
    }

    const REQUESTS: [Request; 5] = [
        Request::Settings,
        Request::Model,
        Request::Search,
        Request::Text,
        Request::Tags,
    ];

    fn rows(id: RequestId, done: bool) -> WorkerToService {
        WorkerToService::SearchRows {
            id,
            rows: Vec::new(),
            done,
        }
    }

    /// Every answer there is, each with the requests it may answer.
    fn answers(id: RequestId) -> [(WorkerToService, &'static [Request]); 8] {
        let reason = || "no".to_owned();
        [
            (
                WorkerToService::TextRead(core_protocol::message::TextRead {
                    task: id,
                    image: 1,
                    model: String::new(),
                    text: "x".into(),
                    boxes: Vec::new(),
                    cut: false,
                }),
                &[Request::Text],
            ),
            (
                WorkerToService::Tagged(core_protocol::message::Tagged {
                    task: id,
                    image: 1,
                    model: String::new(),
                    categories: Vec::new(),
                    description: None,
                }),
                &[Request::Tags],
            ),
            (
                WorkerToService::SettingsApplied { id },
                &[Request::Settings],
            ),
            (rows(id, true), &[Request::Search]),
            (WorkerToService::ModelLoaded { id }, &[Request::Model]),
            (
                WorkerToService::ModelRefused {
                    id,
                    reason: reason(),
                },
                &[Request::Model],
            ),
            (
                WorkerToService::TaskFailed {
                    id,
                    reason: reason(),
                },
                &[
                    Request::Settings,
                    Request::Search,
                    Request::Text,
                    Request::Tags,
                ],
            ),
            (
                WorkerToService::GivenBack {
                    id,
                    reason: reason(),
                },
                &[Request::Text, Request::Tags],
            ),
        ]
    }

    #[test]
    fn answers_nobody_asked_for_do_not_count() {
        let mut e = running(&[], false);
        let run = e.running.as_mut().unwrap();
        let still = Duration::from_secs(9);
        for (msg, fits) in answers(3).iter().chain(&answers(RequestId::MAX)) {
            let out = vec![(4, fits[0]), (5, fits[0])];
            (run.out, run.still) = (out.clone(), still);
            assert_eq!(run.takes(msg), Ok(false), "{msg:?}");
            assert_eq!((&run.out, run.still), (&out, still), "{msg:?}");
        }
        for (msg, fits) in &answers(4) {
            (run.out, run.still) = (vec![(4, fits[0]), (5, fits[0])], still);
            assert_eq!(run.takes(msg), Ok(true), "{msg:?}");
            assert_eq!(
                (&run.out[..], run.still),
                (&[(5, fits[0])][..], Duration::ZERO)
            );
            assert_eq!(run.takes(msg), Ok(false), "only once: {msg:?}");
        }
        // More rows of the same search come.
        run.out = vec![(5, Request::Search)];
        assert_eq!(run.takes(&rows(5, false)), Ok(true));
        assert_eq!(run.takes(&rows(5, false)), Ok(true));
        run.still = still;
        assert_eq!(run.takes(&WorkerToService::Pong { id: 9 }), Ok(true));
        assert_eq!(run.still, still, "a ping is no step");
        assert_eq!(run.takes(&WorkerToService::Progress), Ok(true));
        assert_eq!(run.still, Duration::ZERO);
    }

    #[test]
    fn a_request_takes_only_its_own_kinds_of_answer() {
        let mut e = running(&[], false);
        let run = e.running.as_mut().unwrap();
        let still = Duration::from_secs(9);
        let part = (rows(4, false), &[Request::Search][..]);
        for request in REQUESTS {
            for (msg, fits) in answers(4).iter().chain([&part]) {
                let out = vec![(4, request), (5, request)];
                (run.out, run.still, run.steps) = (out.clone(), still, 7);
                if fits.contains(&request) {
                    assert_eq!(run.takes(msg), Ok(true), "{request:?} {msg:?}");
                    continue;
                }
                assert_eq!(run.takes(msg), Err(NOT_ASKED), "{request:?} {msg:?}");
                assert_eq!((&run.out, run.still, run.steps), (&out, still, 7));
            }
        }
    }

    #[test]
    fn an_answer_of_another_kind_ends_the_plugin() {
        let (plugins, _holds, _told) = with_worker();
        let id = plugins.hand_work("w", 1, &a_file(), ocr).unwrap();
        let send = |msg| message(&plugins, &crate::Log::nowhere(), "w", 1, msg);
        let ended = |msg| matches!(send(msg), Err(why) if why == NOT_ASKED);
        assert!(ended(WorkerToService::SettingsApplied { id }));
        assert!(ended(WorkerToService::ModelLoaded { id }));
        assert!(plugins.take_results().is_empty());
        // To something it was not asked at all it is only dropped.
        let other = WorkerToService::ModelLoaded { id: id + 1 };
        assert!(matches!(send(other), Ok(None)));
        let fits = WorkerToService::TaskFailed {
            id,
            reason: "no".into(),
        };
        assert!(matches!(send(fits), Ok(None)));
        assert_eq!(plugins.take_results().len(), 1);
    }

    #[test]
    fn steps_without_end_do_not_keep_a_plugin_going() {
        let (second, minute) = (Duration::from_secs(1), Duration::from_secs(60));
        let step = |e: &mut Entry, msg: &WorkerToService| {
            assert_eq!(e.running.as_mut().unwrap().takes(msg), Ok(true));
            e.stands_still(second, minute)
        };
        for request in [Request::Text, Request::Search] {
            let more = |id| match request {
                Request::Search => rows(id, false),
                _ => WorkerToService::Progress,
            };
            let mut e = running(&[], false);
            e.running.as_mut().unwrap().out = vec![(4, request), (5, request)];
            // The most a document of 2,000 pages reports.
            assert!((1..=24_000).all(|_| !step(&mut e, &more(4))));
            let hung = (24_001..200_000).find(|_| step(&mut e, &more(4)));
            assert_eq!(hung, Some(MAX_STEPS + 599), "{request:?}");
            // An answer: the next request has all of them again.
            let end = WorkerToService::TaskFailed {
                id: 4,
                reason: "no".into(),
            };
            assert!(!step(&mut e, &end));
            assert!((0..MAX_STEPS).all(|_| !step(&mut e, &more(5))));
        }
    }

    #[test]
    fn steps_without_work_are_not_counted() {
        let mut e = running(&[], false);
        let run = e.running.as_mut().unwrap();
        run.out.clear();
        assert_eq!(run.takes(&WorkerToService::Progress), Ok(true));
        assert_eq!(run.steps, 0);
    }

    #[test]
    fn a_model_may_take_five_minutes_without_a_step() {
        let (plugins, _holds, _told) = with_worker();
        // A file it was asked to read before that.
        const FILE: (RequestId, Request) = (0, Request::Text);
        let out = |e: &mut Entry, asked: Vec<(RequestId, Request)>| {
            e.running.as_mut().unwrap().out = asked;
        };
        let id = plugins.load_model("w", 1, WorkKind::Ocr, "m".into());
        let id = id.unwrap();
        let mut entries = plugins.entries();
        let e = entries.get_mut("w").unwrap();
        let model = (id, Request::Model);
        assert_eq!(e.running.as_ref().unwrap().out.last(), Some(&model));
        out(e, vec![FILE, model]);
        let (second, minute) = (Duration::from_secs(1), Duration::from_secs(60));
        let looks = |e: &mut Entry| {
            e.running.as_mut().unwrap().still = Duration::ZERO;
            (1..).find(|_| e.stands_still(second, minute))
        };
        assert_eq!(looks(e), Some(600), "it is still at the file");
        out(e, vec![model, (id + 1, Request::Text)]);
        assert_eq!(looks(e), Some(300));
        // Loaded: other work has its own time again.
        let run = e.running.as_mut().unwrap();
        assert_eq!(run.takes(&WorkerToService::ModelLoaded { id }), Ok(true));
        assert_eq!(looks(e), Some(600));
        // A plugin that sets less for itself keeps that.
        out(e, vec![model]);
        e.desc.as_mut().unwrap().hung_after_minutes = 2;
        assert_eq!(looks(e), Some(120));
    }

    struct NoProgram;

    impl Process for NoProgram {
        fn kill(&mut self) {}
        fn hand(&mut self, _file: &File) -> Result<u64, String> {
            Err("no program".into())
        }
    }

    const MANIFEST: &str = "name = \"Test plugin\"\nversion = \"1.0.0\"\nkind = \"search\"\n\
        program = \"test-plugin\"\nnetwork = \"none\"\nprotocol = 6\ndescription = \"Test.\"\n";

    /// The plugin's file is fine: it stays enabled and is unpacked once the
    /// folder it goes into can be written.
    #[test]
    fn a_plugin_that_cannot_be_unpacked_for_now_is_tried_again() {
        let top = std::env::temp_dir().join(format!("cs-plugin-again-{}", std::process::id()));
        let _ = fs::remove_dir_all(&top);
        let (staged, files, data) = (top.join("staged"), top.join("files"), top.join("data"));
        for dir in [&staged, &files, &data] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(staged.join("plugin.toml"), MANIFEST).unwrap();
        for program in ["test-plugin", "test-plugin.exe"] {
            fs::write(staged.join(program), b"x").unwrap();
        }
        plugin_file::pack(&staged, &files.join("test.csplugin")).unwrap();
        // A file is where the plugins' folder goes.
        fs::write(data.join("plugins"), b"x").unwrap();
        let timing = PluginTiming {
            restart_first: Duration::ZERO,
            ..PluginTiming::default()
        };
        let plugins = Plugins::new(&data, &files, Rights::AsService, timing);
        let on = PluginConf {
            on: true,
            ..PluginConf::default()
        };
        let confs = BTreeMap::from([("test".to_owned(), on)]);
        let log = crate::Log::nowhere();
        plugins.sync(&confs, &log);
        let row = plugins.status().remove(0);
        assert!(row.on && row.state == PluginState::Starting, "{row:?}");
        assert!(row.reason.contains("could not be made"), "{row:?}");

        fs::remove_file(data.join("plugins")).unwrap();
        plugins.sync(&confs, &log);
        let row = plugins.status().remove(0);
        assert_eq!((row.name.as_str(), row.on), ("Test plugin", true));
        assert_eq!(row.reason, "");
        fs::remove_dir_all(top).unwrap();
    }

    fn switch(key: &str, on: bool) -> Setting {
        Setting {
            key: key.into(),
            value: SettingValue::Bool(on),
        }
    }

    /// An enabled plugin that runs and has work, with these settings.
    fn running(values: &[Setting], card_closed: bool) -> Entry {
        let none = Path::new("none");
        let plugins = Plugins::new(none, none, Rights::Restricted, PluginTiming::default());
        let mut e = plugins.entry(description::parse(MANIFEST), None);
        e.on = true;
        e.values = values.to_vec();
        e.running = Some(Running {
            run: 1,
            queue: mpsc::sync_channel(1).0,
            process: Mutex::new(Box::new(NoProgram)),
            greeted: true,
            settings_id: None,
            ping: None,
            last_ping: Instant::now(),
            out: vec![(1, Request::Text)],
            still: Duration::ZERO,
            steps: 0,
            gave_back: false,
            card_closed,
        });
        e
    }

    #[test]
    fn only_time_the_service_was_awake_counts_as_standing_still() {
        let mut e = running(&[], false);
        let minute = Duration::from_secs(60);
        assert!(!e.stands_still(minute * 600, minute), "the computer slept");
        let looks = (1..).find(|_| e.stands_still(Duration::from_secs(1), minute));
        assert_eq!(looks, Some(600 - LONGEST_GAP.as_secs()));
    }

    #[test]
    fn a_plugin_that_cannot_be_started_is_tried_again_later_and_later() {
        let longest = PluginTiming::default().restart_max;
        let mut e = running(&[], false);
        let first = e.launch_wait;
        assert_eq!(e.not_started("in use", longest), first);
        assert!(e.launch_wait > first && e.on);
        assert_eq!(e.state, PluginState::Restarting);
    }

    #[test]
    fn a_plugin_that_stops_with_the_gpu_or_npu_goes_on_without_them() {
        let t = PluginTiming::default();
        for key in ["gpu", "npu"] {
            let values = [switch(key, true), switch("other", true)];
            let mut e = running(&values, false);
            let now = Instant::now();
            assert!(e.on_card());
            assert_eq!(e.count_stop(now, &t), After::Again);
            assert_eq!(e.count_stop(now, &t), After::WithoutCard);
            assert!(!e.on_card());
            // The ticks stay; only what it is sent changes.
            assert_eq!(e.values, values);
            assert_eq!(e.values_now(), [switch(key, false), switch("other", true)]);

            // Without them it is the plugin's own fault.
            assert_eq!(e.count_stop(now, &t), After::Again);
            assert_eq!(e.count_stop(now, &t), After::Again);
            assert_eq!(e.count_stop(now, &t), After::Off);
        }
        let mut e = running(&[switch("gpu", false)], false);
        let now = Instant::now();
        assert!(!e.on_card());
        for after in [After::Again, After::Again, After::Off] {
            assert_eq!(e.count_stop(now, &t), after);
        }
    }

    #[test]
    fn the_gpu_and_npu_are_used_again_after_five_minutes() {
        let mut e = running(&[switch("gpu", true)], false);
        let now = Instant::now();
        assert!(!e.card_back(now), "they are used");
        e.card_off = Some(now + CARD_AGAIN);
        assert!(!e.card_back(now + CARD_AGAIN / 2));
        // A file it stands still on ends first.
        e.running.as_mut().unwrap().still = LONGEST_GAP;
        assert!(!e.card_back(now + CARD_AGAIN));
        e.running.as_mut().unwrap().still = Duration::ZERO;
        assert!(e.card_back(now + CARD_AGAIN));
        assert!(!e.card_back(now + CARD_AGAIN), "told once");
        assert!(wants_card(&e.values_now()));
    }

    #[test]
    fn a_plugin_moves_to_the_gpu_and_npu_only_when_it_wants_them() {
        let now = Instant::now();
        let later = now + SIGN_IN_WAIT;
        let on = [switch("npu", false), switch("gpu", true)];
        assert!(running(&on, true).card_due(later));
        assert!(!running(&on, false).card_due(later), "it has them");
        assert!(!running(&[switch("gpu", false)], true).card_due(later));

        let mut e = running(&on, true);
        e.card_look = later;
        assert!(!e.card_due(now));
        assert!(e.card_due(later));
        e.card_off = Some(later + CARD_AGAIN);
        assert!(!e.card_due(later));
        let mut e = running(&on, true);
        e.running.as_mut().unwrap().greeted = false;
        assert!(!e.card_due(later), "it is only starting");
    }

    #[test]
    fn where_the_system_gives_no_gpu_or_npu_none_is_looked_for() {
        let values = [switch("npu", true), switch("gpu", true)];
        assert_eq!(running(&values, false).values_sent(), values);
        let mut closed = running(&values, true);
        let off = [switch("npu", false), switch("gpu", false)];
        assert_eq!(closed.values_sent(), off);
        assert!(closed.card_due(Instant::now()), "it still moves to them");
        closed.running = None;
        assert_eq!(closed.values_sent(), values);
    }

    #[test]
    fn a_source_to_take_the_place_of_others_goes_without_what_all_of_them_do() {
        let source = |volume, replaces| crate::settings::Source {
            volume,
            replaces,
            ..Default::default()
        };
        let mut s = Settings {
            sources: vec![source(1, vec![]), source(2, vec![]), source(3, vec![1, 2])],
            ..Settings::default()
        };
        let of = |s: &Settings, at: usize| s.sources[at].without_plugins.clone();
        let ocr = ["ocr".to_owned()];
        take_plugins(&mut s, 1, &ocr);
        assert_eq!((of(&s, 0), of(&s, 2)), (ocr.to_vec(), vec![]));
        take_plugins(&mut s, 2, &ocr);
        assert_eq!(of(&s, 2), ocr);
        take_plugins(&mut s, 1, &[]);
        assert!(of(&s, 2).is_empty());
    }

    #[test]
    fn a_restricted_worker_whose_network_is_not_shut_is_not_fit_for_images() {
        assert!(!network_shut(Rights::Restricted, false));
        assert!(network_shut(Rights::Restricted, true));
    }

    fn asked(folder: &str, name: &str) -> Asked {
        let now = Instant::now();
        Asked {
            folder: folder.into(),
            name: name.into(),
            id: 1,
            first_by: now,
            all_by: now,
            got: false,
            sent: 0,
        }
    }

    fn names(asked: &[Asked]) -> Vec<&str> {
        asked.iter().map(|a| a.name.as_str()).collect()
    }

    #[test]
    fn plugins_of_one_search_get_labels_of_their_own() {
        let mut a = vec![asked("a", "Mail"), asked("b", "Notes")];
        unique_names(&mut a);
        assert_eq!(names(&a), ["Mail", "Notes"]);

        // A name made to look like another's label is told apart too.
        let mut a = vec![
            asked("a", "Notes"),
            asked("b", "Notes"),
            asked("c", "Notes (a)"),
        ];
        unique_names(&mut a);
        assert_eq!(names(&a), ["Notes (a)", "Notes (b)", "Notes (a) (c)"]);

        // The longest name keeps its folder and stays within the limit.
        let long = "\u{1F600}".repeat(64);
        let folder = "f".repeat(MAX_FOLDER_NAME);
        let mut a = vec![asked(&folder, &long), asked("g", &long)];
        unique_names(&mut a);
        assert!(a.iter().all(|x| x.name.len() <= MAX_LABEL));
        assert!(a[0].name.ends_with(&format!(" ({folder})")));
    }
}
