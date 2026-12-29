//! The search history in the window: the pane at the left of the results,
//! what its lines and the list under the search box do, Settings > Search >
//! Search history, and `history.toml`. How it looks is in
//! [`ui_tray::history_view`].

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Rect, Sense, Vec2, pos2};
use ui_tray::history::{self, History};
use ui_tray::history_view::{Clock, Did, Pane};
use ui_tray::search_box::{Focus, SearchBox};
use ui_tray::shortcut::HistoryChoice;
use ui_tray::user_file::{Loaded, Retry};
use ui_tray::window_file::{HISTORY_WIDTH, PREVIEW_WIDTH, WindowFile};
use ui_tray::{format, say};

use crate::preview_view::RESULTS;
use crate::settings_page::{self, SavedEdit};
use crate::{SaveDialog, Window};

/// Deleting the history asks first.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Question {
    Clear,
    TurnOff,
}

/// What the window keeps for the history.
pub(crate) struct Searches {
    pub(crate) history: History,
    path: Option<std::path::PathBuf>,
    /// Why `history.toml` could not be read or written; shown in Settings.
    problem: Option<String>,
    write_problem: Option<String>,
    writable: bool,
    /// Changed since it was last written.
    changed: bool,
    again: Retry,
    pub(crate) watch: history::Watch,
    pub(crate) search_box: SearchBox,
    /// The searches in the list under the empty search box in the last
    /// frame; 0 without the list.
    pub(crate) listed: usize,
    pub(crate) pane: Pane,
    pub(crate) on: bool,
    pub(crate) width: f32,
    pub(crate) shortcut: HistoryChoice,
    pub(crate) question: Option<Question>,
}

impl Searches {
    pub(crate) fn new(file: &WindowFile) -> Self {
        let path = history::path().ok();
        let loaded = path.as_deref().map_or_else(Loaded::nowhere, history::load);
        // A shortcut chosen for something else stays that one's.
        let others = [file.shortcut.0, file.preview_shortcut.0];
        let shortcut = file.history_shortcut.0.filter(|s| {
            let same = |other: &Option<_>| *other == Some(*s);
            !others.iter().any(same)
        });
        Self {
            history: loaded.value,
            path,
            problem: loaded.problem,
            write_problem: None,
            writable: loaded.writable,
            changed: false,
            again: Retry::default(),
            watch: history::Watch::new(Instant::now()),
            search_box: SearchBox::default(),
            listed: 0,
            pane: Pane::default(),
            on: file.history,
            width: file.history_width,
            shortcut: HistoryChoice(shortcut),
            question: None,
        }
    }
}

impl Searches {
    /// Searches are kept: in the list, in a damaged file set aside, or in a
    /// file that could not be opened.
    fn holds_any(&self) -> bool {
        !self.history.is_empty()
            || !self.writable && self.path.is_some()
            || self.path.as_deref().is_some_and(history::is_set_aside)
    }

    /// Everything kept goes, from the disk too.
    fn delete_all(&mut self) {
        self.history.clear();
        let Some(path) = &self.path else {
            return;
        };
        let done =
            history::delete_set_aside(path).and_then(|()| history::save(path, &self.history));
        self.changed = false;
        self.again = Retry::default();
        self.write_problem = match done {
            Ok(()) => {
                self.writable = true;
                self.problem = None;
                None
            }
            Err(e) => Some(format!(
                "The search history could not be deleted: {e}. Try again."
            )),
        };
    }
}

/// Seconds since 1970, UTC.
fn now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

impl Window {
    /// Once a frame: the search in the box is kept once it was left alone.
    pub(crate) fn watch_search(&mut self) {
        let runs = self.model.searching() && self.model.query_error.is_none();
        let s = &mut self.searches;
        s.changed |= s.watch.see(
            &mut s.history,
            &self.model.text,
            runs,
            Instant::now(),
            now(),
        );
    }

    /// One of the results was used: the search is kept.
    pub(crate) fn search_used(&mut self) {
        let s = &mut self.searches;
        s.changed |= s.watch.used(&mut s.history, now());
    }

    /// Puts a whole search in the box and runs it.
    pub(crate) fn put_search(&mut self, text: &str) {
        self.fresh();
        self.searches.watch.put();
        self.model.search(text);
        // The pane keeps the keyboard when Enter chose the search there.
        if !self.searches.pane.has_focus() {
            self.focus = Some(Focus::End);
        }
    }

    pub(crate) fn toggle_history(&mut self) {
        self.searches.on = !self.searches.on;
        if self.searches.on {
            self.searches.pane.open();
        } else {
            self.searches.pane.closed();
            self.focus = Some(Focus::End);
        }
    }

    /// Saves a search; one that is saved is opened for editing.
    pub(crate) fn save_or_edit(&mut self, text: &str) {
        let Some(i) = self.model.saved().at(text) else {
            self.save_dialog = Some(SaveDialog::new(text));
            return;
        };
        let edit = SavedEdit::new(i, &self.model.saved().searches[i]);
        self.saved_open = Some(edit.into_view());
        self.settings_page = settings_page::SEARCH;
        self.model.show_settings(true);
    }

    /// What was chosen in the pane or in the list under the search box.
    pub(crate) fn history_did(&mut self, did: Did) {
        match did {
            Did::Run(text) => {
                self.searches.search_box.reset();
                self.put_search(&text);
            }
            Did::Save(text) => self.save_or_edit(&text),
            Did::Remove(text) => {
                self.searches.history.remove(&text);
                self.searches.changed = true;
                self.searches.search_box.unpick();
            }
            Did::ShowAll => {
                self.searches.on = true;
                self.searches.pane.open();
            }
            Did::Clear => self.searches.question = Some(Question::Clear),
            Did::Leave => self.focus = Some(Focus::End),
        }
    }

    /// The pane to the left of the results; nothing while it is closed.
    pub(crate) fn history_pane(&mut self, ui: &mut egui::Ui) {
        if !self.searches.on || !self.on_search() {
            self.searches.pane.closed();
            return;
        }
        let whole = ui.available_rect_before_wrap();
        let [least, _, most] = HISTORY_WIDTH;
        let beside = RESULTS
            + if self.preview_on {
                PREVIEW_WIDTH[0]
            } else {
                0.0
            };
        let room = (whole.width() - beside).clamp(least, most);
        let width = self.searches.width.min(room);
        let zone = localtime::Zone::now();
        let clock = Clock {
            now: now(),
            offset_at: &|t| zone.offset_at(t),
        };
        let saved = self.model.saved();
        let s = &mut self.searches;
        let did = egui::Panel::left("history")
            .resizable(false)
            .exact_size(width)
            .show_inside(ui, |ui| {
                s.pane
                    .show(ui, &s.history, &clock, &|t| saved.at(t).is_some())
            })
            .inner;
        // Its right edge is dragged, as the preview's left one is.
        let edge = Rect::from_center_size(
            pos2(whole.left() + width, whole.center().y),
            Vec2::new(8.0, whole.height()),
        );
        let response = ui.interact(edge, ui.id().with("history-edge"), Sense::drag());
        // Linux: see the columns' edges.
        if cfg!(windows) && (response.hovered() || response.dragged()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if response.dragged()
            && let Some(at) = response.interact_pointer_pos()
        {
            s.width = (at.x - whole.left()).clamp(least, room);
        }
        if let Some(did) = did {
            self.history_did(did);
        }
    }

    /// Settings > Search > Search history.
    pub(crate) fn history_settings(&mut self, ui: &mut egui::Ui) {
        let s = &self.searches;
        for p in [&s.problem, &s.write_problem].into_iter().flatten() {
            say::error(ui, p);
        }
        let mut keep = s.history.keep();
        let page = settings_page::SEARCH;
        if self
            .tick(ui, page, &mut keep, "Keep search history")
            .changed()
        {
            if keep || !self.searches.holds_any() {
                self.searches.history.set_keep(keep);
                self.searches.changed = true;
            } else {
                self.searches.question = Some(Question::TurnOff);
            }
        }
        say::tick_explanation(
            ui,
            "The last 1,000 searches are kept on this computer. Turning this off deletes them.",
        );
        settings_page::gap(ui);
        let any = self.searches.holds_any();
        ui.add_enabled_ui(any, |ui| {
            if self.button(ui, page, "Clear history").clicked() {
                self.searches.question = Some(Question::Clear);
            }
        });
    }

    /// The question before the history is deleted.
    pub(crate) fn confirm_history(&mut self, ctx: &egui::Context) {
        let Some(question) = self.searches.question else {
            return;
        };
        let count = self.searches.history.entries().len() as u64;
        let what = if count == 0 {
            "Delete the search history?".to_owned()
        } else {
            format!("Delete {}?", format::plural(count, "search", "searches"))
        };
        let title = match question {
            Question::Clear => "Clear history",
            Question::TurnOff => "Turn off search history",
        };
        let Some(yes) = settings_page::ask(ctx, title, &what, "Delete") else {
            return;
        };
        self.searches.question = None;
        if yes {
            if question == Question::TurnOff {
                self.searches.history.set_keep(false);
            }
            self.searches.delete_all();
        }
    }

    /// Writes `history.toml` after a change; a failure is shown in
    /// Settings, and the write is made again later, or now when the program
    /// ends.
    pub(crate) fn write_history(&mut self, ends: bool) {
        let s = &mut self.searches;
        let again = s.again.due() || ends && s.again.waits();
        if !(std::mem::take(&mut s.changed) || again) || !s.writable {
            return;
        }
        s.write_problem = s.path.as_ref().and_then(|p| {
            let e = history::save(p, &s.history).err()?;
            Some(format!(
                "The search history could not be saved: {e}. It is tried again by itself."
            ))
        });
        s.again.wrote(s.write_problem.is_none());
    }
}
