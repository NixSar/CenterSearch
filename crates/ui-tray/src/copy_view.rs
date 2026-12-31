//! Opening and copying the files of paired computers: the menu entries, how
//! far the copying is, and the files that were not copied. The copying
//! itself is in [`ui_tray::copying`].

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

use core_protocol::message::ResultRow;
use eframe::egui;
use ui_tray::copying::unfinished_files::UnfinishedFiles;
use ui_tray::copying::{self, Copying, Goal, Item, News, Why, names};
use ui_tray::drag_out::Step;
use ui_tray::{format, peer_files, say};

use crate::Window;

/// The folder chosen for the files; none when the dialog was cancelled.
type Chosen = (Option<PathBuf>, Vec<Item>);

/// The files that are copied to a folder, or those that are opened.
#[derive(Default)]
struct Copies1 {
    running: Option<Copying>,
    /// The files not copied, by name, and why; shown until closed.
    failed: Vec<(String, Why)>,
}

pub(crate) struct Copies {
    /// "Copy to folder…".
    to_folder: Copies1,
    /// "Open", which does not wait for the others.
    to_open: Copies1,
    /// The folder dialog runs on a thread of its own.
    chosen: (Sender<Chosen>, Receiver<Chosen>),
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
            to_folder: Copies1::default(),
            to_open: Copies1::default(),
            chosen: mpsc::channel(),
        }
    }
}

impl Copies1 {
    /// Copies the files after those that are being copied.
    fn add(&mut self, ctx: &egui::Context, items: Vec<Item>, goal: &Goal) {
        let items = match &self.running {
            Some(running) => match running.add(items, goal) {
                Ok(()) => return,
                Err(items) => items,
            },
            None => items,
        };
        self.failed.clear();
        let named: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let ctx = ctx.clone();
        let started = UnfinishedFiles::of_user()
            .and_then(|files| Copying::start(items, goal, files, move || ctx.request_repaint()));
        match started {
            Ok(running) => self.running = Some(running),
            Err(_) => {
                let failed = named.into_iter().map(|name| (name, Why::CannotSave));
                self.failed.extend(failed);
            }
        }
    }

    /// Takes in what came of the copying; the files to open.
    fn follow(&mut self) -> Vec<PathBuf> {
        let mut open = Vec::new();
        while let Some(news) = self.running.as_ref().and_then(Copying::news) {
            match news {
                News::Failed(name, why) => self.failed.push((name, why)),
                News::Open(file) => open.push(file),
                News::Over => self.running = None,
            }
        }
        open
    }

    /// The box of the files that were not copied (`what`: "copied" or
    /// "opened").
    fn failed_box(&mut self, ui: &mut egui::Ui, what: &'static str) {
        if self.failed.is_empty() {
            return;
        }
        egui::Panel::bottom(egui::Id::new(("not", what)))
            .resizable(true)
            .default_size(110.0)
            .min_size(60.0)
            .show_inside(ui, |ui| {
                let files = format::plural(self.failed.len() as u64, "file", "files");
                let title = format!("{files} not {what}");
                let closed = say::until_closed(ui, say::error, Some(&title));
                let row = ui.text_style_height(&egui::TextStyle::Body);
                egui::ScrollArea::vertical()
                    .auto_shrink([false, false])
                    .show_rows(ui, row, self.failed.len(), |ui, seen| {
                        for (name, why) in &self.failed[seen] {
                            failed_row(ui, row, name, why.text());
                        }
                    });
                if closed {
                    self.failed.clear();
                }
            });
    }
}

/// The name on the left, the reason on the right.
fn failed_row(ui: &mut egui::Ui, height: f32, name: &str, why: &str) {
    let size = egui::vec2(ui.available_width(), height);
    let right = egui::Layout::right_to_left(egui::Align::Center);
    ui.allocate_ui_with_layout(size, right, |ui| {
        ui.add_space(8.0);
        ui.label(why);
        let left = egui::Layout::left_to_right(egui::Align::Center);
        ui.with_layout(left, |ui| ui.add(egui::Label::new(name).truncate()));
    });
}

impl Copies {
    /// The window goes: a file nobody sees any more is not opened, and
    /// after Quit nothing is copied any further.
    pub(crate) fn window_gone(&self, quitting: bool) {
        let to_folder = self.to_folder.running.as_ref().filter(|_| quitting);
        for running in to_folder.into_iter().chain(&self.to_open.running) {
            running.cancel();
        }
        #[cfg(not(windows))]
        if quitting {
            peer_files::quit();
        }
    }
}

/// Why none of the selected rows can be copied; `None` when one can.
pub(crate) fn none_copied(rows: &[(&str, &ResultRow)]) -> Option<Why> {
    refusal(rows.iter().map(|(_, row)| copying::not_copied(row)))
}

/// Why none of the selected rows' files can be opened; `None` when one can.
pub(crate) fn none_opened(rows: &[(&str, &ResultRow)]) -> Option<Why> {
    let files = rows.iter().filter(|(_, row)| !row.is_dir);
    refusal(files.map(|(_, row)| {
        copying::not_copied(row).or(names::is_program(&row.name).then_some(Why::Program))
    }))
}

/// The first reason, when there is one for each.
fn refusal(mut reasons: impl Iterator<Item = Option<Why>>) -> Option<Why> {
    let first = reasons.next()??;
    reasons.all(|r| r.is_some()).then_some(first)
}

impl Window {
    /// Copies the files into CenterSearch's own folder and opens them there.
    pub(crate) fn open_from_peers(&mut self, ctx: &egui::Context, items: Vec<Item>) {
        if let Some(status) = &self.model.status {
            let folder = PathBuf::from(&status.index_folder);
            self.copies.to_open.add(ctx, items, &Goal::Open(folder));
        }
    }

    /// Says why nothing of these can be pasted or dropped, if so.
    fn refused(&mut self, items: &[Item]) -> bool {
        let missing = peer_files::missing();
        let why = |item: &Item| item.refused.or(missing);
        let refused = items.iter().all(|item| why(item).is_some());
        if refused {
            let failed = items.iter().filter_map(|i| Some((i.name.clone(), why(i)?)));
            self.copies.to_folder.failed.extend(failed);
        }
        refused
    }

    /// Ctrl+C and "Copy": the files and folders can be pasted.
    pub(crate) fn peers_to_clipboard(&mut self, ctx: &egui::Context, items: Vec<Item>) {
        if !self.refused(&items) {
            let what = "The files could not be put on the clipboard".to_owned();
            self.in_background(ctx, what, move || peer_files::copy(items));
        }
    }

    /// Rows of paired computers were pulled out of their table.
    pub(crate) fn drag_from_peers(&mut self, ctx: &egui::Context, items: Vec<Item>) {
        if self.refused(&items) {
            return;
        }
        let ctx = ctx.clone();
        let step = self.drag.begin_with(
            move || Ok(Some(peer_files::to_drag(items)?.into())),
            move || ctx.request_repaint(),
        );
        if let Step::Refused(why) = step {
            self.open_error = Some(why);
        }
    }

    /// Asks for the folder, then copies the files into it.
    pub(crate) fn copy_from_peers(&mut self, ctx: &egui::Context, items: Vec<Item>) {
        let mut dialog = rfd::FileDialog::new().set_title("Copy to folder");
        if let Some(folder) = &self.save_folder {
            dialog = dialog.set_directory(folder);
        }
        let named: Vec<String> = items.iter().map(|i| i.name.clone()).collect();
        let tell = self.copies.chosen.0.clone();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("copy-to".into())
            .spawn(move || {
                let _ = tell.send((dialog.pick_folder(), items));
                ctx.request_repaint();
            });
        if spawned.is_err() {
            let failed = named.into_iter().map(|name| (name, Why::CannotSave));
            self.copies.to_folder.failed.extend(failed);
        }
    }

    /// Takes in the folder chosen and what came of the copying.
    pub(crate) fn follow_copies(&mut self, ctx: &egui::Context) {
        while let Ok((folder, items)) = self.copies.chosen.1.try_recv() {
            if let Some(folder) = folder {
                self.save_folder = Some(folder.clone());
                let goal = Goal::Folder(folder);
                self.copies.to_folder.add(ctx, items, &goal);
            }
        }
        self.copies.to_folder.follow();
        for file in self.copies.to_open.follow() {
            self.open(ctx, file);
        }
    }

    /// How far the copying is, a line with Cancel for each, and the files
    /// not copied.
    pub(crate) fn copies_panel(&mut self, ui: &mut egui::Ui) {
        let copies = &mut self.copies;
        let running = [(&copies.to_folder, false), (&copies.to_open, true)]
            .map(|(copies, opens)| copies.running.as_ref().map(|r| (r, opens)));
        if running.iter().any(Option::is_some) {
            egui::Panel::bottom("copies")
                .resizable(false)
                .show_inside(ui, |ui| {
                    for (running, opens) in running.into_iter().flatten() {
                        ui.horizontal(|ui| {
                            if ui.button("Cancel").clicked() {
                                running.cancel();
                            }
                            let line = copying::line(&running.progress(), opens);
                            ui.add(egui::Label::new(line).truncate());
                        });
                    }
                });
        }
        copies.to_folder.failed_box(ui, "copied");
        copies.to_open.failed_box(ui, "opened");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_is_refused_only_when_nothing_selected_can_be_done() {
        let no = Some(Why::NotAllowed);
        assert_eq!(refusal([no, Some(Why::Program)].into_iter()), no);
        assert_eq!(refusal([no, None].into_iter()), None);
        assert_eq!(refusal([None, no].into_iter()), None);
        assert_eq!(refusal([].into_iter()), None);
    }
}
