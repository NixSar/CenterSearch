//! A worker plugin: hardware, models, and work on handed images.

use std::fs::{self, File};
use std::io::{self, PipeReader, PipeWriter, Read};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use centersearch_tests::test_dir;
use core_protocol::frame;
use core_protocol::handshake::{Hello, HelloReply};
use core_protocol::message::{
    CategoryScore, MAX_LABEL, RequestId, ServiceToWorker, Tagged, TextRead, WorkerTask,
    WorkerToService,
};

use crate::{Done, Ended, Hardware, Plugin, Setting, SettingValue, Work, WorkKind, serve_with};

#[derive(Default)]
struct Reader {
    model: String,
    on_the_processor: bool,
}

impl Plugin for Reader {
    fn apply_settings(&mut self, values: &[Setting]) -> Result<(), String> {
        self.on_the_processor = !values.is_empty();
        Ok(())
    }

    fn hardware(&mut self) -> Option<Hardware> {
        Some(match self.on_the_processor {
            true => Hardware {
                name: "Processor".into(),
                memory_mb: 0,
                device: "processor".into(),
            },
            false => Hardware {
                name: "Test card".into(),
                memory_mb: 2048,
                device: "GPU".into(),
            },
        })
    }

    fn load_model(&mut self, _task: WorkKind, path: &Path) -> Result<(), String> {
        if path.ends_with("bad.gguf") {
            return Err("not a model".into());
        }
        self.model = path.display().to_string();
        Ok(())
    }

    fn work(&mut self, work: &mut Work) -> Result<Done, String> {
        let mut text = String::new();
        work.file()
            .read_to_string(&mut text)
            .map_err(|e| e.to_string())?;
        let model = match text.as_str() {
            "panic" => panic!("asked to"),
            "fail" => return Err("cannot read it".into()),
            "card" => return Ok(Done::GiveBack("the GPU failed".into())),
            "moves" => {
                self.on_the_processor = true;
                self.model.clone()
            }
            "long" => "m".repeat(MAX_LABEL + 1),
            _ => self.model.clone(),
        };
        if text == "slow" {
            thread::sleep(Duration::from_millis(400));
        }
        if text == "two pages" {
            work.step();
            work.step();
        }
        let tags = Done::Tags {
            model: model.clone(),
            categories: work
                .categories()
                .iter()
                .map(|category| CategoryScore {
                    category: category.clone(),
                    score: 0.5,
                })
                .collect(),
            description: Some(format!("{} {}", work.extension(), text)),
        };
        Ok(match (work.kind(), text.as_str()) {
            (WorkKind::Ocr, "wrong") => tags,
            (WorkKind::Ocr | WorkKind::Text, _) => Done::Text {
                model,
                cut: text.len() > 1000,
                text,
                boxes: Vec::new(),
            },
            _ => tags,
        })
    }
}

/// A plugin that only searches.
struct Plain;
impl Plugin for Plain {}

struct Service {
    from: PipeReader,
    to: PipeWriter,
    plugin: thread::JoinHandle<Result<(), Ended>>,
    dir: PathBuf,
}

/// Starts a plugin; image number N is the file `N` in the test folder.
fn start<P: Plugin>(name: &str, plugin: P) -> Service {
    let dir = test_dir(&format!("plugin-sdk-{name}"));
    let (mut from, plugin_out) = io::pipe().unwrap();
    let (plugin_in, mut to) = io::pipe().unwrap();
    let files = dir.clone();
    let plugin = thread::spawn(move || {
        let files = Box::new(move |number: u64| File::open(files.join(number.to_string())));
        serve_with("Reader", plugin, plugin_in, plugin_out, || {}, files)
    });
    let _: Hello = frame::read_frame(&mut from).unwrap();
    frame::write_frame(&mut to, &HelloReply::Accepted).unwrap();
    Service {
        from,
        to,
        plugin,
        dir,
    }
}

/// A worker, past its hardware report.
fn worker(name: &str) -> Service {
    let mut s = start(name, Reader::default());
    s.send(settings(1000, Vec::new()));
    assert_eq!(s.read(), WorkerToService::SettingsApplied { id: 1000 });
    assert!(matches!(s.read(), WorkerToService::Hardware(_)));
    s
}

fn settings(id: RequestId, values: Vec<Setting>) -> ServiceToWorker {
    ServiceToWorker::Settings { id, values }
}

impl Service {
    fn send(&mut self, m: ServiceToWorker) {
        frame::write_frame(&mut self.to, &m).unwrap();
    }
    fn read(&mut self) -> WorkerToService {
        frame::read_frame(&mut self.from).unwrap()
    }
    fn image(&self, number: u64, content: &str) {
        fs::write(self.dir.join(number.to_string()), content).unwrap();
    }
    fn ocr(&mut self, id: RequestId, file: u64) {
        self.send(ServiceToWorker::Task(WorkerTask::Ocr {
            id,
            image: 40 + id,
            file,
            extension: "png".into(),
        }));
    }
    fn end(mut self) {
        self.send(ServiceToWorker::Shutdown);
        assert!(self.plugin.join().unwrap().is_ok());
    }
}

fn load(id: RequestId, path: &str) -> ServiceToWorker {
    ServiceToWorker::LoadModel {
        id,
        task: WorkKind::Ocr,
        path: path.into(),
    }
}

#[test]
fn a_worker_says_what_it_runs_on_with_the_settings_it_took() {
    let mut s = start("hardware", Reader::default());
    let on_the_processor = Setting {
        key: "gpu".into(),
        value: SettingValue::Bool(false),
    };
    for (id, values, line) in [
        (1, vec![], "Test card (GPU), 2 GB"),
        (2, vec![on_the_processor.clone()], "Processor"),
    ] {
        s.send(settings(id, values));
        assert_eq!(s.read(), WorkerToService::SettingsApplied { id });
        let WorkerToService::Hardware(hardware) = s.read() else {
            panic!()
        };
        assert_eq!(hardware.line(), line);
    }
    // Told once: what follows is the next answer.
    s.send(settings(3, vec![on_the_processor]));
    assert_eq!(s.read(), WorkerToService::SettingsApplied { id: 3 });
    s.send(load(4, "m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 4 });
    s.end();
}

#[test]
fn a_worker_that_goes_on_elsewhere_within_its_work_says_so() {
    let mut s = worker("moves");
    s.send(load(2, "m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 2 });
    s.image(1, "moves");
    s.ocr(3, 1);
    assert!(matches!(s.read(), WorkerToService::TextRead(_)));
    let WorkerToService::Hardware(hardware) = s.read() else {
        panic!()
    };
    assert_eq!(hardware.line(), "Processor");
    s.end();
}

#[test]
fn a_worker_that_can_go_no_further_gives_the_image_back() {
    let mut s = worker("back");
    s.image(1, "card");
    s.ocr(1, 1);
    assert_eq!(
        s.read(),
        WorkerToService::GivenBack {
            id: 1,
            reason: "the GPU failed".into()
        }
    );
    s.end();
}

#[test]
fn a_model_is_loaded_or_refused_with_the_reason() {
    let mut s = worker("models");
    s.send(load(1, "models/m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 1 });
    s.send(load(2, "models/bad.gguf"));
    assert_eq!(
        s.read(),
        WorkerToService::ModelRefused {
            id: 2,
            reason: "not a model".into()
        }
    );
    s.end();
}

#[test]
fn the_handed_image_is_read_and_its_text_comes_back() {
    let mut s = worker("text");
    s.send(load(1, "m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 1 });
    s.image(7, "hello");
    s.ocr(2, 7);
    assert_eq!(
        s.read(),
        WorkerToService::TextRead(TextRead {
            task: 2,
            image: 42,
            model: "m.gguf".into(),
            text: "hello".into(),
            cut: false,
            boxes: Vec::new(),
        })
    );
    s.send(ServiceToWorker::Task(WorkerTask::Tag {
        id: 3,
        image: 9,
        file: 7,
        extension: "jpg".into(),
        categories: vec!["pets".into()],
    }));
    assert_eq!(
        s.read(),
        WorkerToService::Tagged(Tagged {
            task: 3,
            image: 9,
            model: "m.gguf".into(),
            categories: vec![CategoryScore {
                category: "pets".into(),
                score: 0.5
            }],
            description: Some("jpg hello".into()),
        })
    );
    s.end();
}

#[test]
fn a_task_fails_when_its_image_was_not_handed_over_or_the_work_fails() {
    let mut s = worker("fails");
    s.ocr(1, 99);
    assert!(matches!(
        s.read(),
        WorkerToService::TaskFailed { id: 1, .. }
    ));
    s.image(2, "fail");
    s.ocr(2, 2);
    assert_eq!(
        s.read(),
        WorkerToService::TaskFailed {
            id: 2,
            reason: "cannot read it".into()
        }
    );
    s.end();
}

#[test]
fn an_answer_of_another_kind_or_over_a_limit_fails_the_task() {
    let mut s = worker("answers");
    s.image(1, "wrong");
    s.ocr(1, 1);
    assert!(matches!(
        s.read(),
        WorkerToService::TaskFailed { id: 1, .. }
    ));
    s.image(2, "long");
    s.ocr(2, 2);
    assert!(matches!(
        s.read(),
        WorkerToService::TaskFailed { id: 2, .. }
    ));
    s.end();
}

#[test]
fn a_cancelled_task_says_only_that_it_is_over_and_pings_are_answered_meanwhile() {
    let mut s = worker("cancel");
    s.send(load(9, "m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 9 });
    s.image(1, "slow");
    s.image(2, "next");
    s.ocr(1, 1);
    s.send(ServiceToWorker::Ping { id: 5 });
    assert_eq!(s.read(), WorkerToService::Pong { id: 5 });
    s.send(ServiceToWorker::CancelTask { id: 1 });
    s.ocr(2, 2);
    assert!(matches!(
        s.read(),
        WorkerToService::TaskFailed { id: 1, .. }
    ));
    let answer = s.read();
    let WorkerToService::TextRead(done) = answer else {
        panic!("{answer:?}")
    };
    assert_eq!((done.task, done.text.as_str()), (2, "next"));
    s.end();
}

#[test]
fn the_steps_of_a_file_arrive_before_its_answer() {
    let mut s = worker("steps");
    s.send(load(1, "m.gguf"));
    assert_eq!(s.read(), WorkerToService::ModelLoaded { id: 1 });
    s.image(1, "two pages");
    s.ocr(2, 1);
    assert_eq!(s.read(), WorkerToService::Progress);
    assert_eq!(s.read(), WorkerToService::Progress);
    assert!(matches!(s.read(), WorkerToService::TextRead(done) if done.task == 2));
    s.end();
}

#[test]
fn a_panic_in_the_work_ends_the_worker() {
    let mut s = worker("panic");
    s.image(1, "panic");
    s.ocr(1, 1);
    thread::sleep(Duration::from_millis(200));
    s.send(ServiceToWorker::Ping { id: 2 });
    assert!(matches!(s.plugin.join().unwrap(), Err(Ended::Panicked)));
}

#[test]
fn a_plugin_that_only_searches_reports_nothing_and_refuses_image_work() {
    let mut s = start("plain", Plain);
    s.send(load(1, "m.gguf"));
    assert!(matches!(
        s.read(),
        WorkerToService::ModelRefused { id: 1, .. }
    ));
    s.image(1, "x");
    s.ocr(2, 1);
    assert!(matches!(
        s.read(),
        WorkerToService::TaskFailed { id: 2, .. }
    ));
    s.send(ServiceToWorker::Search {
        id: 3,
        text: "x".into(),
        rows: 5,
    });
    assert_eq!(
        s.read(),
        WorkerToService::SearchRows {
            id: 3,
            rows: Vec::new(),
            done: true
        }
    );
    s.end();
}
