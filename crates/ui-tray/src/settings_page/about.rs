//! Settings > About: the version, updates, the licence, where the data is
//! and what CenterSearch is built with.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;
use ui_tray::update_download::{self, Download, Ended, Failed};
use ui_tray::updates::{self, Found};
use ui_tray::window_file::WindowFile;
use ui_tray::{folders, icon, say};

use super::{ABOUT, NAME_WIDTH, gap, line};
use crate::Window;

const SAYS: &str = "Finds any file as you type, by its name or by the text in it.";

/// Whether this system's installer offers the OCR plugin that reads on the
/// NPU; only that plugin holds ONNX Runtime.
const NPU: bool = cfg!(all(windows, target_arch = "aarch64"));
const ONNX_RUNTIME: &str = "ONNX Runtime";

/// What does the main work, its page and what it is used for. All are named
/// in CREDITS.md.
const BUILT_WITH: [(&str, &str, &str); 14] = [
    (
        "PaddleOCR",
        "https://github.com/PaddlePaddle/PaddleOCR",
        "AI models that read text",
    ),
    (
        "ncnn",
        "https://github.com/Tencent/ncnn",
        "runs the models on the GPU and the CPU",
    ),
    (
        ONNX_RUNTIME,
        "https://github.com/microsoft/onnxruntime",
        "runs the models on the NPU",
    ),
    (
        "PDFium",
        "https://pdfium.googlesource.com/pdfium/",
        "PDF documents",
    ),
    (
        "anydoc",
        "https://crates.io/crates/anydoc",
        "Office and other documents",
    ),
    ("FFmpeg", "https://ffmpeg.org", "videos and music"),
    (
        "dav1d",
        "https://code.videolan.org/videolan/dav1d",
        "AV1 videos",
    ),
    ("image", "https://github.com/image-rs/image", "pictures"),
    (
        "Heifer",
        "https://github.com/HarpeLm/Heifer",
        "HEIC and AVIF pictures",
    ),
    ("egui", "https://github.com/emilk/egui", "this window"),
    (
        "RustCrypto",
        "https://github.com/RustCrypto",
        "encryption of the stored text",
    ),
    (
        "redb",
        "https://github.com/cberner/redb",
        "storage of the text",
    ),
    (
        "snow",
        "https://github.com/mcginty/snow",
        "the connection of paired computers",
    ),
    (
        "ICU4X",
        "https://github.com/unicode-org/icu4x",
        "searching in every alphabet",
    ),
];

/// The check for a newer version.
#[derive(Default)]
pub(crate) struct Updates {
    /// "Check for updates when CenterSearch starts".
    pub at_start: bool,
    /// The newest version a check found; empty before the first.
    pub newest: String,
    /// "Not now" was clicked for this version.
    pub hidden: String,
    /// What the last check since the start gave.
    found: Option<Found>,
    coming: Option<Receiver<Found>>,
    /// The installer of the newest version on its way.
    download: Option<Download>,
    download_failed: Option<Failed>,
}

impl Updates {
    pub fn new(file: &WindowFile) -> Self {
        Self {
            at_start: file.check_updates,
            newest: file.newest_version.clone(),
            hidden: file.hidden_version.clone(),
            ..Self::default()
        }
    }

    /// Asks on a thread of its own.
    pub fn check(&mut self, ctx: &egui::Context) {
        if self.coming.is_some() {
            return;
        }
        self.download_failed = None;
        let (tell, coming) = mpsc::channel();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new()
            .name("updates".into())
            .spawn(move || {
                let _ = tell.send(updates::check());
                ctx.request_repaint();
            });
        match started {
            Ok(_) => self.coming = Some(coming),
            Err(e) => self.found = Some(Found::Failed(e.to_string())),
        }
    }

    /// Whether the installer of the newest version can be downloaded.
    fn offered(&self) -> bool {
        self.coming.is_none()
            && self.download.is_none()
            && !matches!(self.found, Some(Found::NoCurl | Found::Failed(_)))
            && updates::is_newer(&self.newest)
            && update_download::installer(&self.newest).is_some()
    }

    fn start_download(&mut self, ctx: &egui::Context) {
        self.download_failed = None;
        if updates::curl().is_none() {
            self.found = Some(Found::NoCurl);
            return;
        }
        let ctx = ctx.clone();
        match Download::start(&self.newest, move || ctx.request_repaint()) {
            Ok(download) => self.download = Some(download),
            Err(_) => self.download_failed = Some(Failed::Download),
        }
    }

    /// Takes what a check gave and how a download ended. Called each frame.
    pub fn take(&mut self) {
        if let Some(ended) = self.download.as_ref().and_then(Download::ended) {
            self.download = None;
            self.download_failed = match ended {
                Ended::Failed(why) => Some(why),
                Ended::Opened | Ended::Cancelled => None,
            };
        }
        let Some(coming) = &self.coming else {
            return;
        };
        let found = match coming.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Found::Failed("the check ended early".into()),
        };
        if let Found::Version(version) = &found {
            self.newest.clone_from(version);
        }
        self.found = Some(found);
        self.coming = None;
    }

    /// The version to tell above the results.
    fn told(&self) -> Option<&str> {
        let wanted = self.at_start && self.newest != self.hidden;
        (wanted && updates::is_newer(&self.newest)).then_some(self.newest.as_str())
    }
}

impl Window {
    /// The row above the results that says a newer version is there.
    pub(crate) fn update_row(&mut self, ui: &mut egui::Ui) {
        let Some(version) = self.updates.told().map(str::to_owned) else {
            return;
        };
        line(ui, |ui| {
            ui.strong(format!("CenterSearch {version} is available."));
            if ui.button("Open download page").clicked() {
                self.open(ui.ctx(), PathBuf::from(updates::DOWNLOAD));
            }
            if ui.button("Not now").clicked() {
                self.updates.hidden = version;
            }
        });
    }

    /// A link to a page of the project or of what it is built with.
    fn web(&mut self, ui: &mut egui::Ui, text: &str, address: &str) {
        if ui.link(text).on_hover_text(address).clicked() {
            self.open(ui.ctx(), PathBuf::from(address));
        }
    }

    pub(super) fn about(&mut self, ui: &mut egui::Ui) {
        if say::until_closed(ui, say::error, self.open_error.as_deref()) {
            self.open_error = None;
        }
        ui.horizontal(|ui| {
            let icon = self.about_icon.get_or_insert_with(|| {
                let size = 128;
                let picture = egui::ColorImage::from_rgba_unmultiplied(
                    [size as usize; 2],
                    &icon::pixels(size),
                );
                ui.ctx()
                    .load_texture("about-icon", picture, egui::TextureOptions::LINEAR)
            });
            ui.image((icon.id(), egui::Vec2::splat(64.0)));
            ui.vertical(|ui| {
                ui.heading("CenterSearch");
                ui.label(format!("Version {}", updates::VERSION));
                ui.add(egui::Label::new(SAYS).wrap());
            });
        });
        ui.add_space(28.0);
        self.group(ui, ABOUT, "Updates", Self::updates_group);
        self.group(ui, ABOUT, "License", |s, ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Free and open source, under the");
                s.web(ui, "MIT license", "https://opensource.org/license/mit");
                ui.label("or the");
                s.web(
                    ui,
                    "Apache License 2.0",
                    "https://www.apache.org/licenses/LICENSE-2.0",
                );
            });
            if NPU {
                let text = "The OCR plugin that reads on the NPU, offered by the installer, \
                    contains libraries by Qualcomm that are not open source.";
                ui.add(egui::Label::new(text).wrap());
            }
        });
        self.group(ui, ABOUT, "Source code and issues", |s, ui| {
            s.web(ui, "CenterSearch on GitHub", updates::PROJECT);
            s.web(ui, "Report a problem or ask for a feature", updates::ISSUES);
        });
        self.group(ui, ABOUT, "Installation", Self::installation_group);
        self.group(ui, ABOUT, "Your data", Self::data_group);
        self.group(ui, ABOUT, "Built with", |s, ui| {
            egui::Grid::new("built-with")
                .min_col_width(NAME_WIDTH - 20.0)
                .spacing([20.0, 6.0])
                .show(ui, |ui| {
                    for (name, address, does) in BUILT_WITH {
                        if name == ONNX_RUNTIME && !NPU {
                            continue;
                        }
                        s.web(ui, name, address);
                        ui.label(does);
                        ui.end_row();
                    }
                });
        });
    }

    fn updates_group(&mut self, ui: &mut egui::Ui) {
        let checking = self.updates.coming.is_some();
        let offered = self.updates.offered();
        line(ui, |ui| {
            if let Some(download) = &self.updates.download {
                ui.label(format!(
                    "Downloading CenterSearch {}: {}%",
                    download.version,
                    download.percent()
                ));
                if ui.button("Cancel").clicked() {
                    download.cancel();
                }
                return;
            }
            match &self.updates.found {
                _ if checking => {
                    ui.label("Checking…");
                }
                Some(Found::NoCurl) => {
                    say::warning(ui, "Updates cannot be checked: curl is not installed.");
                }
                Some(Found::Failed(why)) => {
                    say::error(
                        ui,
                        &format!(
                            "Updates could not be checked: {why}. Check the internet connection, then try again."
                        ),
                    );
                }
                _ if updates::is_newer(&self.updates.newest) => {
                    ui.strong(format!(
                        "CenterSearch {} is available.",
                        self.updates.newest
                    ));
                }
                Some(Found::Version(_)) => {
                    ui.label("You have the latest version.");
                }
                None => {
                    ui.label("Not checked since CenterSearch started.");
                }
            }
            if !offered {
                self.check_now(ui);
            } else if self
                .button(ui, ABOUT, "Download and open installer")
                .clicked()
            {
                self.updates.start_download(ui.ctx());
            }
        });
        // In a narrow window there is no room for it beside the other button.
        if offered {
            line(ui, |ui| self.check_now(ui));
        }
        if let Some(why) = self.updates.download_failed {
            say::error(ui, why.text());
        }
        if !checking && self.updates.found == Some(Found::NoCurl) {
            say::explanation(ui, "Install curl, then check again.");
        }
        gap(ui);
        let mut at_start = self.updates.at_start;
        let label = "Check for updates when CenterSearch starts";
        if self.tick(ui, ABOUT, &mut at_start, label).changed() {
            self.updates.at_start = at_start;
        }
        say::tick_explanation(
            ui,
            "Asks GitHub for the number of the latest version. Nothing about you or your files is \
             sent.",
        );
    }

    /// "Check now", and the download page where it helps.
    fn check_now(&mut self, ui: &mut egui::Ui) {
        let checking = self.updates.coming.is_some();
        let asks = ui.add_enabled_ui(!checking, |ui| self.button(ui, ABOUT, "Check now"));
        if asks.inner.clicked() {
            self.updates.check(ui.ctx());
        }
        let page = matches!(self.updates.found, Some(Found::NoCurl | Found::Failed(_)))
            || updates::is_newer(&self.updates.newest);
        if page && !checking {
            self.web(ui, "Open download page", updates::DOWNLOAD);
        }
    }

    fn data_group(&mut self, ui: &mut egui::Ui) {
        let status = self.model.status.as_ref();
        let kept = status.map(|s| {
            let folders = [&s.index_folder, &s.settings_folder, &s.logs_folder];
            folders.map(String::clone)
        });
        if let Some([index, service, log]) = kept {
            let mut rows = vec![("Index and stored text", index.clone())];
            if service != index {
                rows.push(("Settings of indexing", service));
            }
            if !log.is_empty() {
                rows.push(("Log", log));
            }
            for (name, folder) in rows {
                self.row(ui, ABOUT, name, |_, ui| {
                    ui.label(folder);
                });
                gap(ui);
            }
        }
        if let Ok(own) = folders::user_settings() {
            self.row(ui, ABOUT, "Your settings", |s, ui| {
                ui.label(own.display().to_string());
                if s.button(ui, ABOUT, "Open folder").clicked() {
                    s.open(ui.ctx(), own);
                }
            });
        }
    }

    /// The choice made at the installation.
    fn installation_group(&mut self, ui: &mut egui::Ui) {
        if let Some(status) = self.model.status.as_ref() {
            let (choice, means) = if status.administrator_rights {
                ADMINISTRATOR_RIGHTS
            } else {
                USER_RIGHTS
            };
            ui.label(choice);
            say::explanation(ui, means);
            gap(ui);
        }
        if let Ok(program) = std::env::current_exe()
            && let Some(folder) = program.parent()
        {
            self.row(ui, ABOUT, "Program", |_, ui| {
                ui.label(folder.display().to_string());
            });
        }
    }
}

/// What each choice of the installation is called, and what it means.
const ADMINISTRATOR_RIGHTS: (&str, &str) = (
    "Installed with administrator rights",
    "Indexes files from all users.",
);
const USER_RIGHTS: (&str, &str) = (
    "Installed with user rights",
    "Indexes only the files you can open. Works only while you are signed in.",
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_version_is_told_once_wanted_and_until_it_is_hidden() {
        let mut updates = Updates {
            newest: "999.0.0".into(),
            ..Updates::default()
        };
        assert_eq!(updates.told(), None, "the check at start is off");
        updates.at_start = true;
        assert_eq!(updates.told(), Some("999.0.0"));
        updates.hidden = "999.0.0".into();
        assert_eq!(updates.told(), None);
        updates.newest = "999.0.1".into();
        assert_eq!(updates.told(), Some("999.0.1"));
        updates.newest = updates::VERSION.into();
        assert_eq!(updates.told(), None);
    }

    #[test]
    fn what_a_check_gave_is_taken() {
        let mut updates = Updates::default();
        let (tell, coming) = mpsc::channel();
        updates.coming = Some(coming);
        updates.take();
        assert!(updates.coming.is_some() && updates.found.is_none());
        tell.send(Found::Version("1.2.3".into())).unwrap();
        updates.take();
        assert!(updates.coming.is_none());
        assert_eq!(updates.newest, "1.2.3");
        // A check that fails keeps the version found before.
        let (tell, coming) = mpsc::channel();
        updates.coming = Some(coming);
        tell.send(Found::NoCurl).unwrap();
        updates.take();
        assert_eq!(updates.found, Some(Found::NoCurl));
        assert_eq!(updates.newest, "1.2.3");
    }

    #[test]
    fn the_installer_is_offered_for_a_newer_version_only() {
        let mut updates = Updates {
            newest: "999.0.0".into(),
            ..Updates::default()
        };
        assert!(updates.offered(), "found before the start");
        updates.found = Some(Found::Version("999.0.0".into()));
        assert!(updates.offered());
        for found in [Found::NoCurl, Found::Failed("why".into())] {
            updates.found = Some(found);
            assert!(!updates.offered());
        }
        updates.found = None;
        updates.coming = Some(mpsc::channel().1);
        assert!(!updates.offered(), "while it checks");
        updates.coming = None;
        for newest in [updates::VERSION, "1.0.0", ""] {
            updates.newest = newest.into();
            assert!(!updates.offered(), "{newest}");
        }
    }

    #[test]
    fn all_it_is_built_with_is_in_the_credits() {
        let credits = include_str!("../../../../CREDITS.md");
        for (name, address, _) in BUILT_WITH {
            assert!(credits.contains(&format!("[{name}]({address})")), "{name}");
        }
    }
}
