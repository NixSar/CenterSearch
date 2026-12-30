//! Opening and copying the files of paired computers: the menu entries, how
//! far the copying is, and the files that were not copied. The copying
//! itself is in [`ui_tray::copying`].

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use core_protocol::message::ResultRow;
use eframe::egui;
use ui_tray::copying::unfinished_files::UnfinishedFiles;
use ui_tray::copying::{self, Copying, Goal, Item, names};
use ui_tray::say;

use crate::Window;

const BUSY: &str = "Another file is being copied. Wait for it or cancel it.";
const ONE_FILE: &str = "Select one file to open it.";

/// The folder chosen for the files; none when the dialog was cancelled.
type Chosen = (Option<PathBuf>, Vec<Item>);

pub(crate) struct Copies {
    running: Option<Copying>,
    /// The files not copied, by name, and why; shown until closed.
    failed: Vec<(String, String)>,
    /// The folder dialog runs on a thread of its own.
    chosen: (Sender<Chosen>, Receiver<Chosen>),
    choosing: bool,
}

impl Default for Copies {
    fn default() -> Self {
        // What a crash left behind goes, away from the window: a drive may
        // take its time.
        let _ = std::thread::Builder::new()
            .name("copies-clean".into())
            .spawn(|| {
                if let Ok(files) = UnfinishedFiles::of_user() {
                    files.clean();
                }
            });
        Self {
            running: None,
            failed: Vec::new(),
            chosen: mpsc::channel(),
            choosing: false,
        }
    }
}

impl Copies {
    fn is_busy(&self) -> bool {
        self.running.is_some() || self.choosing
    }

    /// The window goes: a file nobody sees any more is not opened, and
    /// after Quit nothing is copied any further.
    pub(crate) fn window_gone(&self, quitting: bool) {
        if let Some(running) = self.running.as_ref().filter(|r| quitting || r.opens) {
            running.cancel();
        }
    }
}

impl Window {
    /// Why the selected rows' files cannot be opened; `None` when they can.
    pub(crate) fn not_opened(&self, rows: &[(&str, &ResultRow)]) -> Option<&'static str> {
        let [(_, row)] = rows else {
            return Some(ONE_FILE);
        };
        copying::not_copied(row)
            .or(names::is_program(&row.name).then_some(copying::PROGRAM))
            .or(self.copies.is_busy().then_some(BUSY))
    }

    /// Why none of them can be copied; `None` when one can.
    pub(crate) fn none_copied(&self, rows: &[(&str, &ResultRow)]) -> Option<&'static str> {
        let mut reasons = rows.iter().map(|(_, row)| copying::not_copied(row));
        let first = reasons.next()?;
        if first.is_some() && reasons.all(|r| r.is_some()) {
            return first;
        }
        self.copies.is_busy().then_some(BUSY)
    }

    /// Copies the file into CenterSearch's own folder and opens it there.
    pub(crate) fn open_from_peer(&mut self, ctx: &egui::Context, item: Item) {
        if let Some(status) = &self.model.status {
            let folder = PathBuf::from(&status.index_folder);
            self.start_copies(ctx, vec![item], Goal::Open(folder));
        }
    }

    /// Asks for the folder, then copies the files into it.
    pub(crate) fn copy_from_peers(&mut self, ctx: &egui::Context, items: Vec<Item>) {
        let mut dialog = rfd::FileDialog::new().set_title("Copy to folder");
        if let Some(folder) = &self.save_folder {
            dialog = dialog.set_directory(folder);
        }
        let tell = self.copies.chosen.0.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("copy-to".into())
            .spawn(move || {
                let _ = tell.send((dialog.pick_folder(), items));
                ctx.request_repaint();
            });
        match spawned {
            Ok(_) => self.copies.choosing = true,
            Err(e) => {
                self.open_error = Some(format!("The folder dialog could not be opened: {e}."));
            }
        }
    }

    fn start_copies(&mut self, ctx: &egui::Context, items: Vec<Item>, goal: Goal) {
        self.copies.failed.clear();
        let ctx = ctx.clone();
        let started = UnfinishedFiles::of_user()
            .and_then(|files| Copying::start(items, goal, files, move || ctx.request_repaint()));
        match started {
            Ok(running) => self.copies.running = Some(running),
            Err(e) => {
                self.open_error = Some(format!("Copying did not start: {e}. Try again."));
            }
        }
    }

    /// Takes in the folder chosen and what came of the copying.
    pub(crate) fn follow_copies(&mut self, ctx: &egui::Context) {
        if let Ok((folder, items)) = self.copies.chosen.1.try_recv() {
            self.copies.choosing = false;
            if let Some(folder) = folder {
                self.save_folder = Some(folder.clone());
                self.start_copies(ctx, items, Goal::Folder(folder));
            }
        }
        if let Some(outcome) = self.copies.running.as_ref().and_then(Copying::outcome) {
            self.copies.running = None;
            self.copies.failed = outcome.failed;
            if let Some(file) = outcome.open {
                self.open(ctx, file);
            }
        }
    }

    /// How far the copying is, with Cancel, and the files not copied.
    pub(crate) fn copies_panel(&mut self, ui: &mut egui::Ui) {
        let copies = &mut self.copies;
        if copies.running.is_none() && copies.failed.is_empty() {
            return;
        }
        egui::Panel::bottom("copies")
            .resizable(false)
            .show_inside(ui, |ui| {
                if let Some(running) = &copies.running {
                    let progress = running.progress();
                    ui.horizontal(|ui| {
                        if ui.button("Cancel").clicked() {
                            running.cancel();
                        }
                        let line = copying::line(&progress, running.opens);
                        ui.add(egui::Label::new(line).truncate());
                    });
                }
                if copies.failed.is_empty() {
                    return;
                }
                let count = copies.failed.len() as u64;
                let files = ui_tray::format::plural(count, "file was", "files were");
                let title = format!("{files} not copied:");
                if say::until_closed(ui, say::error, Some(&title)) {
                    copies.failed.clear();
                }
                egui::ScrollArea::vertical()
                    .id_salt("not-copied")
                    .max_height(120.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        for (name, why) in &copies.failed {
                            ui.add(egui::Label::new(format!("{name}: {why}")).wrap());
                        }
                    });
            });
    }
}
