//! A CenterSearch plugin for the tests, built on plugin-sdk. Not shipped.
//!
//! It answers a search with the matching titles of 10,000 made-up ones
//! ("title 00000" to "title 09999"). Its settings make it misbehave:
//!
//! - `crash_on` (text): a search for exactly this ends the program.
//! - `slow_ms` (int): each search waits this long first.
//! - `garbage_on` (text): a search for exactly this writes bytes that are
//!   no message to the service.
//!
//! With a file `start` beside its program it waits that many milliseconds
//! before it says hello.
//!
//! Searches that report what the plugin may do, one row each:
//!
//! - `reach <host:port>`: "reached" or "not reached: <why>" (2 s at most).
//! - `service <path>` (Linux): the same for a socket among the files.
//! - `write <path>`: "written" or "not written: <why>"; a written file is
//!   removed again. A relative path is in the data folder.
//! - `where`: the current folder (its data folder).
//!
//! As a worker (`kind = "worker"` in its `plugin.toml`) it gives back the
//! bytes of each handed image as the image's text; `image_work` lists the
//! contents that make it misbehave. A model file whose bytes start with
//! `bad` is refused.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use plugin_sdk::{
    CategoryScore, Done, Hardware, Plugin, PluginRow, RowOpen, Search, Setting, SettingValue,
    TextBox, Work, WorkKind,
};

#[derive(Default)]
struct TestPlugin {
    crash_on: String,
    garbage_on: String,
    slow: Duration,
    /// The model loaded, as a worker.
    model: String,
}

fn row(title: impl Into<String>) -> PluginRow {
    PluginRow {
        title: title.into(),
        detail: "test plugin".into(),
        open: RowOpen::Nothing,
    }
}

impl Plugin for TestPlugin {
    fn apply_settings(&mut self, values: &[Setting]) -> Result<(), String> {
        for v in values {
            match (v.key.as_str(), &v.value) {
                ("crash_on", SettingValue::Text(t)) => self.crash_on = t.clone(),
                ("garbage_on", SettingValue::Text(t)) => self.garbage_on = t.clone(),
                ("slow_ms", SettingValue::Int(n)) => {
                    self.slow = Duration::from_millis((*n).clamp(0, 600_000) as u64)
                }
                // The service adds these to what the plugin reads.
                ("endings", _) => {}
                _ => return Err(format!("no setting {}", v.key)),
            }
        }
        Ok(())
    }

    fn search(&mut self, search: &Search) -> Result<Vec<PluginRow>, String> {
        let text = search.text();
        if !self.crash_on.is_empty() && text == self.crash_on {
            std::process::exit(3);
        }
        if !self.garbage_on.is_empty() && text == self.garbage_on {
            let mut out = std::io::stdout();
            out.write_all(&[5, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff])
                .and_then(|()| out.flush())
                .map_err(|e| e.to_string())?;
            return Ok(Vec::new());
        }
        thread::sleep(self.slow);
        if let Some(target) = text.strip_prefix("reach ") {
            return Ok(vec![row(reach(target))]);
        }
        #[cfg(unix)]
        if let Some(path) = text.strip_prefix("service ") {
            return Ok(vec![row(
                match std::os::unix::net::UnixStream::connect(path) {
                    Ok(_) => "reached".into(),
                    Err(e) => format!("not reached: {e}"),
                },
            )]);
        }
        if let Some(path) = text.strip_prefix("write ") {
            return Ok(vec![row(write(Path::new(path)))]);
        }
        if text == "where" {
            let here = std::env::current_dir().map_err(|e| e.to_string())?;
            return Ok(vec![row(here.display().to_string())]);
        }
        Ok((0..10_000)
            .map(|i| format!("title {i:05}"))
            .filter(|t| t.contains(text))
            .take(search.rows() as usize)
            .map(row)
            .collect())
    }

    fn hardware(&mut self) -> Option<Hardware> {
        Some(Hardware {
            name: "Test card".into(),
            memory_mb: 4096,
            device: "GPU".into(),
        })
    }

    /// A model file whose content starts with `bad` is refused.
    fn load_model(&mut self, _task: WorkKind, path: &Path) -> Result<(), String> {
        let mut start = [0u8; 3];
        let read = fs::File::open(path).and_then(|mut f| f.read(&mut start));
        match read {
            Err(_) => Err("The test worker cannot read the model file.".into()),
            Ok(n) if &start[..n] == b"bad" => {
                Err("This is not a model the test worker can load.".into())
            }
            Ok(_) => {
                self.model = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Ok(())
            }
        }
    }

    fn work(&mut self, work: &mut Work) -> Result<Done, String> {
        if self.model.is_empty() && work.kind() != WorkKind::Text {
            return Err("No model is loaded.".into());
        }
        let model = match self.model.as_str() {
            "" => "test",
            model => model,
        };
        image_work(model, work)
    }
}

/// Bytes of an image the worker reads at most.
const READ_AT_MOST: u64 = 4096;

/// As a worker it gives back the bytes of the handed image as its text.
/// An image's content makes it misbehave:
///
/// - `BM...`, a BMP: "invoice" in it is on a line of its own, and a drawn
///   page always has that line.
/// - `crash`: the program ends.
/// - `fail`: the work fails.
/// - `back`: the image is given back.
/// - `slow:<ms>`: the work takes this long.
/// - `steps:<ms>`: the same, with a step every tenth of a second.
/// - `open:<path>`: the text says whether the worker could open that path
///   itself: "opened" or "not opened".
/// - `closed:<path>`: the work fails when the worker could open that path
///   itself.
fn image_work(model: &str, work: &mut Work) -> Result<Done, String> {
    let mut bytes = Vec::new();
    work.file()
        .take(READ_AT_MOST)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&bytes).trim().to_string();
    if text.starts_with("crash") {
        std::process::exit(3);
    }
    if text.starts_with("back") {
        return Ok(Done::GiveBack("the test card failed".into()));
    }
    if text.starts_with("fail") {
        return Err("The test worker was told to fail.".into());
    }
    if let Some(ms) = text.strip_prefix("slow:") {
        let ms = ms.trim().parse::<u64>().unwrap_or(0).min(600_000);
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until && !work.is_cancelled() {
            thread::sleep(Duration::from_millis(20));
        }
    }
    if let Some(ms) = text.strip_prefix("steps:") {
        let ms = ms.trim().parse::<u64>().unwrap_or(0).min(600_000);
        let until = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < until && !work.is_cancelled() {
            thread::sleep(Duration::from_millis(100));
            work.step();
        }
    }
    if let Some(path) = text.strip_prefix("closed:") {
        if fs::File::open(path.trim()).is_ok() {
            return Err("The test worker opened the path itself.".into());
        }
        text = "not opened".into();
    }
    if let Some(path) = text.strip_prefix("open:") {
        text = match fs::File::open(path.trim()) {
            Ok(_) => "opened".into(),
            Err(_) => "not opened".into(),
        };
    }
    Ok(match work.kind() {
        WorkKind::Tag => Done::Tags {
            model: model.into(),
            categories: work
                .categories()
                .iter()
                .map(|category| CategoryScore {
                    category: category.clone(),
                    score: if text.contains(category.as_str()) {
                        0.9
                    } else {
                        0.1
                    },
                })
                .collect(),
            description: Some(text),
        },
        _ => {
            let boxes = if bytes.starts_with(b"BM") {
                vec![TextBox {
                    x: 0.1,
                    y: 0.2,
                    width: 0.3,
                    height: 0.05,
                    text: "Invoice 2048".into(),
                    confidence: 0.9,
                }]
            } else {
                Vec::new()
            };
            Done::Text {
                model: model.into(),
                cut: text.contains("cut"),
                text,
                boxes,
            }
        }
    })
}

fn reach(target: &str) -> String {
    let addr = match target.to_socket_addrs().map(|mut a| a.next()) {
        Ok(Some(a)) => a,
        Ok(None) => return "not reached: no address".into(),
        Err(e) => return format!("not reached: {e}"),
    };
    match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(_) => "reached".into(),
        Err(e) => format!("not reached: {e}"),
    }
}

fn write(path: &Path) -> String {
    match fs::write(path, b"test plugin") {
        Ok(()) => {
            let _ = fs::remove_file(path);
            "written".into()
        }
        Err(e) => format!("not written: {e}"),
    }
}

fn main() {
    let start = std::env::current_exe().and_then(|p| fs::read_to_string(p.with_file_name("start")));
    if let Some(ms) = start.ok().and_then(|s| s.trim().parse().ok()) {
        thread::sleep(Duration::from_millis(ms));
    }
    plugin_sdk::run("Test plugin", TestPlugin::default())
}
