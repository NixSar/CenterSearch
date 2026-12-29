//! Settings > Indexing: the drives and folders that are indexed, and those
//! that are added without being asked for.

use std::sync::mpsc::{self, TryRecvError};

use core_protocol::message::{PluginKind, SourceStatus, Status};
use eframe::egui;
use ui_tray::model::Step;
use ui_tray::secret_text::SecretText;
use ui_tray::{format, model, say, share_sign_in};

use super::pick::Pick;
use super::table::Table;
use super::{INDEXING, between, gap, line};
use crate::Window;

pub(super) const ADD: &str = "Add";
/// The widest a path is shown.
const PATH: f32 = 420.0;
const AUTOMATIC: &str = "Automatic";
const IGNORE_LIST: &str = "Default ignore list";
const EXCLUDED: &str = "Excluded folders";
const NOT_BY: &str = "Exclude from plugins";
/// Where the two lists of a location and the second name stand.
const FOLDER_LIST: f32 = 150.0;
const PLUGIN_NAME: f32 = 500.0;
const PLUGIN_LIST: f32 = 670.0;
/// The least room for the second list beside the first.
const LIST_LEAST: f32 = 200.0;

/// The username and password typed for a share (Linux).
pub(crate) struct ShareSignInRow {
    user: String,
    password: SecretText,
    remember: bool,
}

impl Default for ShareSignInRow {
    fn default() -> Self {
        Self {
            user: String::new(),
            password: SecretText::default(),
            remember: true,
        }
    }
}

/// What is asked for in the two lists of a location.
#[derive(Debug, PartialEq, Eq)]
enum Asked {
    AddFolders,
    Remove(String),
    /// Excluded from this plugin, or no longer.
    Without(String, bool),
}

/// The folders a location leaves out, and the plugins that do not index it.
/// Side by side in the same columns at every location, or below each other
/// where the page is too narrow. `workers`: the folder and the name of each
/// plugin that works on files; `name` draws the name of an option.
fn exclusion_lists(
    ui: &mut egui::Ui,
    s: &SourceStatus,
    workers: &[(String, String)],
    name: &mut dyn FnMut(&mut egui::Ui, &str),
) -> Option<Asked> {
    let beside = ui.available_width() >= PLUGIN_LIST + LIST_LEAST;
    let mut plugins = None;
    let folders = line(ui, |ui| {
        let from = ui.cursor().min.x;
        let to = |ui: &mut egui::Ui, at: f32| {
            ui.add_space((from + at - ui.cursor().min.x).max(0.0));
        };
        name(ui, EXCLUDED);
        to(ui, FOLDER_LIST);
        let folders = excluded_folders(ui, s);
        if beside && !workers.is_empty() {
            to(ui, PLUGIN_NAME);
            name(ui, NOT_BY);
            to(ui, PLUGIN_LIST);
            plugins = excluded_plugins(ui, s, workers);
        }
        folders
    });
    if !beside && !workers.is_empty() {
        line(ui, |ui| {
            let from = ui.cursor().min.x;
            name(ui, NOT_BY);
            let at = from + PLUGIN_LIST - PLUGIN_NAME;
            ui.add_space((at - ui.cursor().min.x).max(0.0));
            plugins = excluded_plugins(ui, s, workers);
        });
    }
    folders.or(plugins)
}

/// The list of the excluded folders, with "Add folders…" below it.
fn excluded_folders(ui: &mut egui::Ui, s: &SourceStatus) -> Option<Asked> {
    let full = |folder: &str| {
        let path = std::path::Path::new(&s.folders_top).join(folder);
        path.display().to_string()
    };
    let chosen: Vec<&str> = s.excluded.iter().map(String::as_str).collect();
    let mut asked = None;
    let r = egui::ComboBox::from_id_salt(("excluded-folders", s.volume))
        .selected_text(model::chosen_text(&chosen, "folders", 36))
        .wrap_mode(egui::TextWrapMode::Extend)
        .height(f32::INFINITY)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            if !chosen.is_empty() {
                asked = folder_rows(ui, &chosen, &full).map(Asked::Remove);
                ui.separator();
            }
            if ui.button("Add folders…").clicked() {
                asked = Some(Asked::AddFolders);
                ui.close();
            }
        });
    if let [one] = chosen[..] {
        r.response.on_hover_text(full(one));
    }
    asked
}

/// A tick for each plugin that works on files; a ticked one does not index
/// the location.
fn excluded_plugins(
    ui: &mut egui::Ui,
    s: &SourceStatus,
    workers: &[(String, String)],
) -> Option<Asked> {
    let without = |folder: &String| s.without_plugins.contains(folder);
    let chosen = workers.iter().filter(|(folder, _)| without(folder));
    let chosen: Vec<&str> = chosen.map(|(_, name)| name.as_str()).collect();
    let mut asked = None;
    egui::ComboBox::from_id_salt(("excluded-plugins", s.volume))
        .selected_text(model::chosen_text(&chosen, "plugins", 30))
        .wrap_mode(egui::TextWrapMode::Extend)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
        .show_ui(ui, |ui| {
            for (folder, name) in workers {
                let mut ticked = without(folder);
                if ui.checkbox(&mut ticked, name).changed() {
                    asked = Some(Asked::Without(folder.clone(), ticked));
                }
            }
        });
    asked
}

/// The excluded folders, each with "×"; eight are in view, the others
/// scroll. Gives the one to remove.
fn folder_rows(
    ui: &mut egui::Ui,
    folders: &[&str],
    full: &dyn Fn(&str) -> String,
) -> Option<String> {
    let mut remove = None;
    let shown: Vec<_> = folders
        .iter()
        .map(|folder| {
            let text = egui::WidgetText::from(model::cut_middle(folder, 48));
            let wrap = Some(egui::TextWrapMode::Extend);
            text.into_galley(ui, wrap, f32::INFINITY, egui::TextStyle::Body)
        })
        .collect();
    let widest = shown.iter().map(|g| g.size().x).fold(0.0, f32::max);
    let row = ui.spacing().interact_size.y.max(super::line_height(ui));
    let step = row + ui.spacing().item_spacing.y;
    egui::ScrollArea::vertical()
        .max_height(8.0 * step)
        .show(ui, |ui| {
            for (folder, text) in folders.iter().zip(shown) {
                ui.horizontal(|ui| {
                    ui.set_min_height(row);
                    let beside = widest - text.size().x + 14.0;
                    ui.label(text).on_hover_text(full(folder));
                    ui.add_space(beside);
                    let r = ui.add(egui::Button::new("×").frame_when_inactive(false));
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Remove")
                    });
                    if r.on_hover_text("Remove").clicked() {
                        remove = Some((*folder).to_owned());
                    }
                    // Beside the "×", as the scroll bar takes the clicks
                    // where it lies.
                    let bar = ui.spacing().scroll;
                    ui.add_space(bar.bar_width + bar.bar_inner_margin + bar.bar_outer_margin);
                });
            }
        });
    remove
}

impl Window {
    pub(super) fn indexing(&mut self, ui: &mut egui::Ui) {
        if self.needs_service(ui) {
            return;
        }
        let Some(status) = self.model.status.clone() else {
            return;
        };
        ui.add_enabled_ui(self.connected(), |ui| {
            self.group(ui, INDEXING, "Indexed locations", |s, ui| {
                s.locations(ui, &status);
                between(ui);
                s.add_location(ui);
                if let Some(line) = &s.model.replaced {
                    ui.label(line);
                }
                s.refusal(ui, ADD);
            });
            self.group(ui, INDEXING, AUTOMATIC, |s, ui| {
                let mut fixed = status.fixed_drives;
                if s.tick(ui, INDEXING, &mut fixed, "Index all hard drives and SSDs")
                    .changed()
                {
                    s.asks_at(AUTOMATIC);
                    s.model.set_indexing(fixed, status.add_new_fixed_drives);
                }
                say::tick_explanation(ui, "Ignores USB sticks and memory cards.");
                gap(ui);
                let mut later = status.add_new_fixed_drives;
                if s.tick(
                    ui,
                    INDEXING,
                    &mut later,
                    "Also index hard drives and SSDs I connect later",
                )
                .changed()
                {
                    s.asks_at(AUTOMATIC);
                    s.model.set_indexing(status.fixed_drives, later);
                }
                s.refusal(ui, AUTOMATIC);
            });
            self.group(ui, INDEXING, "Storage", |s, ui| s.storage(ui, &status));
        });
    }

    /// The sizes on disk of the index and of what plugins read.
    fn storage(&mut self, ui: &mut egui::Ui, status: &Status) {
        for (i, (name, text)) in model::storage(status).into_iter().enumerate() {
            if i > 0 {
                gap(ui);
            }
            self.row(ui, INDEXING, name, |_, ui| {
                ui.label(text);
            });
        }
        if let Some(low) = model::low_space(status) {
            gap(ui);
            say::warning(ui, &low);
        }
    }

    fn locations(&mut self, ui: &mut egui::Ui, status: &Status) {
        if status.sources.is_empty() {
            say::warning(ui, "Nothing is indexed yet. Add a drive or a folder.");
            return;
        }
        let columns = ["Location", "Kind", "Files and folders", "Status", ""];
        let mut table = Table::new(ui, "locations", &columns);
        for s in model::sources_grouped(&status.sources) {
            self.location(ui, &mut table, s, &status.sources);
        }
        table.end(ui);
        if let Some(hint) = model::watch_limit_hint(status) {
            gap(ui);
            say::warning(ui, hint);
        }
    }

    /// One indexed drive or folder: its path, what it is and how it is, with
    /// Remove, and its own settings below.
    fn location(
        &mut self,
        ui: &mut egui::Ui,
        table: &mut Table,
        s: &SourceStatus,
        all: &[SourceStatus],
    ) {
        table.row(ui, |row, ui| {
            let r = row.text(ui, egui::RichText::new(&s.root).strong(), PATH);
            self.mark(ui, INDEXING, &s.root, &r);
            row.cell(ui, |ui| ui.weak(model::source_kind(s)));
            let long = format::plural(s.entries, "file or folder", "files and folders");
            row.number(ui, &format::count(s.entries), &long);
            row.cell(ui, |ui| {
                let (state, text) = model::source_state(s);
                say::status(ui, state, &text);
            });
            row.cell(ui, |ui| {
                if s.sign_in_needed && !s.waiting_for_owner {
                    let free = *self.model.network_step() == Step::Idle;
                    let sign_in = egui::Button::new("Sign in…");
                    if ui.add_enabled(free, sign_in).clicked() {
                        self.asks_at(ADD);
                        self.model.sign_in_to(s.volume, &s.root);
                    }
                }
                if self.button(ui, INDEXING, "Remove").clicked() {
                    self.asks_at(ADD);
                    self.model.remove(s.volume);
                }
            });
        });
        for note in model::source_notes(s, all) {
            ui.weak(note);
        }
        self.exclusions(ui, s);
        if let Some(mut on) = s.ignore_list {
            ui.push_id(("ignore-list", s.volume), |ui| {
                if self.tick(ui, INDEXING, &mut on, IGNORE_LIST).changed() {
                    self.asks_at(ADD);
                    self.model.set_ignore_list(s.volume, on);
                }
                say::tick_explanation(
                    ui,
                    "Ignores temporary files, caches and the system's own files.",
                );
            });
        }
        if s.rescan_minutes > 0 {
            let mut minutes = s.rescan_minutes;
            self.row(ui, INDEXING, "Check for changes every", |_, ui| {
                egui::ComboBox::from_id_salt(("rescan", s.volume))
                    .selected_text(model::minutes_text(minutes))
                    .show_ui(ui, |ui| {
                        for m in model::RESCAN_CHOICES {
                            ui.selectable_value(&mut minutes, m, model::minutes_text(m));
                        }
                    });
            });
            if minutes != s.rescan_minutes {
                self.asks_at(ADD);
                self.model.set_rescan_minutes(s.volume, minutes);
            }
        }
    }

    /// What a location leaves out, and what is asked for there.
    fn exclusions(&mut self, ui: &mut egui::Ui, s: &SourceStatus) {
        let all = self.model.status.iter().flat_map(|status| &status.plugins);
        let workers: Vec<(String, String)> = all
            .filter(|p| p.kind == PluginKind::Worker)
            .map(|p| (p.folder.clone(), p.name.clone()))
            .collect();
        let asked = exclusion_lists(ui, s, &workers, &mut |ui, label| {
            self.name(ui, INDEXING, label);
        });
        match asked {
            None => {}
            Some(Asked::AddFolders) => {
                self.pick(ui.ctx(), Pick::Excluded(s.volume, s.folders_top.clone()));
            }
            Some(Asked::Remove(folder)) => {
                self.asks_at(ADD);
                self.model.remove_excluded(s.volume, &folder);
            }
            Some(Asked::Without(plugin, without)) => {
                self.asks_at(ADD);
                self.model.set_without_plugin(s.volume, &plugin, without);
            }
        }
    }

    /// "Add drive…", "Add folder…" and "Add network folder…", which opens
    /// the row for its path.
    fn add_location(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            if self.button(ui, INDEXING, "Add drive…").clicked() {
                self.pick(ui.ctx(), Pick::Drive);
            }
            if self.button(ui, INDEXING, "Add folder…").clicked() {
                self.pick(ui.ctx(), Pick::Folder);
            }
            if self.button(ui, INDEXING, "Add network folder…").clicked() {
                self.network_open = !self.network_open;
            }
        });
        if self.model.take_network_added() {
            self.network_path.clear();
            self.network_open = false;
        }
        if self.network_open {
            self.network_row(ui);
        }
        self.network_step(ui);
    }

    /// The path of a network folder to add.
    fn network_row(&mut self, ui: &mut egui::Ui) {
        let free = *self.model.network_step() == Step::Idle;
        line(ui, |ui| {
            ui.label("Path:");
            let typed = ui.add_enabled(
                free,
                egui::TextEdit::singleline(&mut self.network_path)
                    .hint_text(r"\\server\share\folder")
                    .desired_width(320.0),
            );
            let entered = typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let add = ui.add_enabled(free, egui::Button::new("Add"));
            if (add.clicked() || entered) && free {
                self.asks_at(ADD);
                let path = ui_tray::network_path(&self.network_path);
                self.model.add_network_folder(path);
            }
            let cancel = ui.add_enabled(free, egui::Button::new("Cancel"));
            if cancel.clicked() {
                self.network_path.clear();
                self.network_open = false;
            }
        });
    }

    /// What happens with the network folder being opened: the check, or the
    /// username and password it wants.
    fn network_step(&mut self, ui: &mut egui::Ui) {
        let (folder, wrong) = match self.model.network_step().clone() {
            Step::Idle => return,
            Step::Checking(folder) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(format!("Checking {}…", folder.path()));
                });
                return;
            }
            Step::SignIn(folder, wrong) => (folder, wrong),
        };
        if cfg!(windows) {
            ui.label("Sign in in the window that Windows opened.");
            return;
        }
        ui.label(format!("Sign in to {}", folder.path()));
        if !wrong.is_empty() {
            say::error(ui, &wrong);
        }
        let keeps = self.model.status.as_ref().is_some_and(|s| s.keeps_sign_in);
        let row = &mut self.share_sign_in;
        let mut entered = false;
        egui::Grid::new("share-sign-in")
            .num_columns(2)
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("Username");
                ui.add(
                    egui::TextEdit::singleline(&mut row.user)
                        .char_limit(core_protocol::message::MAX_LABEL / 4)
                        .desired_width(240.0),
                );
                ui.end_row();
                ui.label("Password");
                let typed = row.password.show(ui, 240.0);
                entered = typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
            });
        if keeps {
            ui.checkbox(&mut row.remember, "Remember");
        } else {
            say::explanation(
                ui,
                "Asks for the password again after each restart, because this computer has no \
                 key store to save it in.",
            );
        }
        let (mut send, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            let filled = !row.user.trim().is_empty();
            let button = ui.add_enabled(filled, egui::Button::new("Sign in"));
            send = button.clicked() || (entered && filled);
            cancel = ui.button("Cancel").clicked();
        });
        if send {
            self.asked_at = ADD.into();
            self.model
                .send_sign_in(&row.user, row.password.text(), keeps && row.remember);
        }
        if cancel {
            self.model.cancel_sign_in();
        }
        if send || cancel {
            row.password.wipe();
        }
    }

    /// Windows: opens the system's sign-in dialog when a share wants a
    /// username and password, on a thread of its own, and takes up how it
    /// ended.
    pub(crate) fn sign_in_by_system(&mut self, ctx: &egui::Context) {
        if let Some(answer) = &self.system_sign_in {
            let done = match answer.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(done) => done,
                Err(TryRecvError::Disconnected) => Ok(false),
            };
            self.system_sign_in = None;
            self.model.system_signed_in(done);
        }
        let Some(share) = self.model.system_sign_in() else {
            return;
        };
        let (tell, answer) = mpsc::channel();
        let (ctx, window) = (ctx.clone(), crate::shell::window());
        // Without the thread its end of the channel is gone, which counts as
        // cancelled in the next frame.
        let _ = std::thread::Builder::new()
            .name("share-sign-in".into())
            .spawn(move || {
                let _ = tell.send(share_sign_in::ask(&share, window));
                ctx.request_repaint();
            });
        self.system_sign_in = Some(answer);
    }
}

#[cfg(test)]
mod tests {
    use core_protocol::message::SourceState;
    use eframe::egui::{Event, Pos2, Rect};

    use super::*;

    fn location(volume: u32, root: &str, excluded: &[String]) -> SourceStatus {
        SourceStatus {
            volume,
            label: String::new(),
            root: root.into(),
            kind: String::new(),
            state: SourceState::Online,
            entries: 1,
            memory_bytes: 0,
            skipped: 0,
            unwatched: 0,
            forget_after_days: None,
            folder: false,
            by_switch: false,
            ignore_list: None,
            found: 0,
            network: false,
            owner: String::new(),
            rescan_minutes: 0,
            waiting_for_owner: false,
            sign_in_needed: false,
            replaces: Vec::new(),
            folders_top: root.into(),
            excluded: excluded.to_vec(),
            without_plugins: Vec::new(),
        }
    }

    /// The lists of these locations, each below its path, drawn in memory.
    struct Page {
        ctx: egui::Context,
        width: f32,
        locations: Vec<SourceStatus>,
        asked: Vec<(u32, Asked)>,
    }

    impl Page {
        fn new(width: f32, locations: Vec<SourceStatus>) -> Self {
            let ctx = egui::Context::default();
            let asked = Vec::new();
            Self {
                ctx,
                width,
                locations,
                asked,
            }
        }

        /// The texts that can be seen, and where.
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(
                    Pos2::ZERO,
                    egui::vec2(self.width, 700.0),
                )),
                events,
                ..Default::default()
            };
            let workers = [("ocr", "OCR"), ("documents", "Documents")]
                .map(|(folder, name)| (folder.to_owned(), name.to_owned()));
            let output = self.ctx.clone().run_ui(input, |ui| {
                crate::settings_page::look(ui);
                for s in &self.locations {
                    ui.label(&s.root);
                    let mut name = |ui: &mut egui::Ui, label: &str| {
                        ui.label(label);
                    };
                    let asked = exclusion_lists(ui, s, &workers, &mut name);
                    self.asked.extend(asked.map(|a| (s.volume, a)));
                }
            });
            let texts = output.shapes.iter().filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => {
                    let rect = Rect::from_min_size(t.pos, t.galley.size());
                    let seen = s.clip_rect.contains(rect.center());
                    seen.then(|| (t.galley.text().to_owned(), rect))
                }
                _ => None,
            });
            texts.collect()
        }

        /// What is drawn once an opened list has its size.
        fn seen(&mut self) -> Vec<(String, Rect)> {
            self.frame(Vec::new());
            self.frame(Vec::new());
            self.frame(Vec::new())
        }

        fn all(&mut self, text: &str) -> Vec<Rect> {
            let seen = self.seen().into_iter();
            seen.filter(|(t, _)| t == text).map(|(_, r)| r).collect()
        }

        fn click(&mut self, pos: Pos2) {
            self.frame(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(vec![Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }
    }

    fn folders(count: usize) -> Vec<String> {
        (1..=count).map(|n| format!("folder {n}")).collect()
    }

    #[test]
    fn the_lists_stand_in_the_same_columns_at_every_location() {
        let long = format!(r"D:\{}", "a long name ".repeat(6));
        let mut page = Page::new(
            1000.0,
            vec![
                location(1, r"C:\", &[]),
                location(2, &long, &["a folder ".repeat(12)]),
                location(3, r"E:\", &folders(3)),
            ],
        );
        for name in [EXCLUDED, NOT_BY] {
            let at = page.all(name);
            assert_eq!(at.len(), 3, "{name}");
            assert!(at.iter().all(|r| (r.left() - at[0].left()).abs() < 0.6));
        }
        // "None" of the first location, and of the plugins of all three.
        let none = page.all("None");
        let [first, plugins @ ..] = none.as_slice() else {
            panic!("no list is drawn");
        };
        assert_eq!(plugins.len(), 3);
        assert!(
            plugins
                .iter()
                .all(|r| (r.left() - plugins[0].left()).abs() < 0.6)
        );
        let three = page.all("3 folders")[0];
        assert!((three.left() - first.left()).abs() < 0.6);
        let (folders, names) = (page.all(EXCLUDED), page.all(NOT_BY));
        for (folder, name) in folders.iter().zip(&names) {
            assert!((folder.center().y - name.center().y).abs() < 0.6);
        }

        // Too narrow for both: the second below the first.
        page.width = 700.0;
        assert!(page.all(NOT_BY)[0].top() > page.all(EXCLUDED)[0].bottom());
    }

    #[test]
    fn a_long_list_scrolls_and_does_not_move_the_page() {
        let list = folders(20);
        let mut page = Page::new(
            1000.0,
            vec![location(1, r"C:\", &list), location(2, r"D:\", &[])],
        );
        let before = page.all(r"D:\")[0];
        let button = page.all("20 folders")[0].center();
        page.click(button);

        assert_eq!(page.all("Add folders…").len(), 1);
        let seen = page.seen();
        let shown = seen
            .iter()
            .filter(|(t, _)| t.starts_with("folder "))
            .count();
        assert_eq!(shown, 8);
        let after = page.all(r"D:\");
        assert!(after.iter().all(|r| *r == before), "{before} {after:?}");

        let second = page.all("×")[1].center();
        page.click(second);
        assert_eq!(page.asked, [(1, Asked::Remove("folder 2".into()))]);
        assert_eq!(page.all("Add folders…").len(), 1, "the list stays open");
        page.asked.clear();

        let add = page.all("Add folders…")[0].center();
        page.click(add);
        assert_eq!(page.asked, [(1, Asked::AddFolders)]);
        assert!(page.all("Add folders…").is_empty(), "the list is closed");
    }

    #[test]
    fn the_list_of_plugins_stays_open_while_ticking() {
        let mut page = Page::new(1000.0, vec![location(1, r"C:\", &[])]);
        let button = page.all("None")[1].center();
        page.click(button);
        let ocr = page.all("OCR")[0].center();
        page.click(ocr);
        assert_eq!(page.asked, [(1, Asked::Without("ocr".into(), true))]);
        page.asked.clear();

        // The button shows the one plugin, beside its line in the list.
        page.locations[0].without_plugins = vec!["ocr".into()];
        assert_eq!(page.all("OCR").len(), 2);
        let documents = page.all("Documents")[0].center();
        page.click(documents);
        assert_eq!(page.asked, [(1, Asked::Without("documents".into(), true))]);
        page.locations[0].without_plugins.push("documents".into());
        assert_eq!(page.all("2 plugins").len(), 1);

        page.click(egui::pos2(20.0, 600.0));
        assert!(page.all("OCR").is_empty(), "a click outside closes it");
    }
}
