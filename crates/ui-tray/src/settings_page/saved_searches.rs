//! Settings > Search > Saved searches: a list; Edit opens one. Needs no
//! service; saved in `searches.toml`.

use eframe::egui;
use ui_tray::saved::SavedSearch;
use ui_tray::{model, say};

use super::table::Table;
use super::{SEARCH, ask, between, gap};
use crate::Window;

/// The widest a saved search is shown.
const TEXT: f32 = 480.0;

/// The saved search that is open for editing: its place in the list, what
/// is typed, and why saving it was refused.
pub(crate) struct SavedEdit {
    at: usize,
    keyword: String,
    text: String,
    columns: bool,
    sort: bool,
    refused: Option<String>,
    /// The page scrolls to it when it is next drawn.
    scroll: bool,
}

impl SavedEdit {
    pub(crate) fn new(at: usize, s: &SavedSearch) -> Self {
        Self {
            at,
            keyword: s.shortcut.clone().unwrap_or_default(),
            text: s.text.clone(),
            columns: s.keep_columns,
            sort: s.keep_sort,
            refused: None,
            scroll: false,
        }
    }

    /// Opened from outside the page.
    pub(crate) fn into_view(self) -> Self {
        Self {
            scroll: true,
            ..self
        }
    }
}

/// Keywords as they are typed: `music:, photos:`.
fn typed(keywords: &[String]) -> String {
    let shown: Vec<String> = keywords.iter().map(|k| format!("{k}:")).collect();
    shown.join(", ")
}

impl Window {
    pub(super) fn saved_searches(&mut self, ui: &mut egui::Ui) {
        for p in [&self.searches_problem, &self.searches_write_problem]
            .into_iter()
            .flatten()
        {
            say::error(ui, p);
        }
        say::explanation(
            ui,
            "Type the keyword and a colon in the search box to use a saved search.",
        );
        gap(ui);
        let list = self.model.saved().searches.clone();
        if list.is_empty() {
            ui.label("No saved searches. Click the star beside the search box to add one.");
        }
        let columns = ["Keyword", "Search", ""];
        let mut table = (!list.is_empty()).then(|| Table::new(ui, "saved", &columns));
        for (i, s) in list.iter().enumerate() {
            let Some(table) = &mut table else {
                break;
            };
            if self.saved_row(ui, table, i, s) {
                // The list changed: the rest is drawn next frame.
                return;
            }
            if self.saved_open.as_ref().is_some_and(|e| e.at == i) {
                self.saved_form(ui);
            }
            if let Some(name) = s.taken() {
                say::warning(
                    ui,
                    &format!(
                        "{name}: is a search filter, so it does not work as a keyword. \
                         Choose another one."
                    ),
                );
            }
            let uses = self.model.saved().uses_of(i);
            if !uses.is_empty() {
                say::explanation(ui, &format!("Uses {}", typed(&uses)));
            }
            let broken = self.model.saved().broken(i);
            if !broken.is_empty() {
                say::warning(
                    ui,
                    &format!(
                        "No saved search has the keyword {} any more, so this search looks for \
                         it as plain text. Edit the search to remove it.",
                        typed(&broken)
                    ),
                );
            }
        }
        if let Some(table) = table {
            table.end(ui);
        }
        between(ui);
        let mut keep_view = self.model.saved().keep_view;
        if self
            .tick(
                ui,
                SEARCH,
                &mut keep_view,
                "New saved searches remember columns and sorting",
            )
            .changed()
        {
            self.model.set_keep_view(keep_view);
        }
    }

    /// One saved search with Edit and Remove; whether it was removed.
    fn saved_row(
        &mut self,
        ui: &mut egui::Ui,
        table: &mut Table,
        i: usize,
        s: &SavedSearch,
    ) -> bool {
        let remove = table.row(ui, |row, ui| {
            let keyword = s.shortcut.as_ref().map(|k| format!("{k}:"));
            row.cell(ui, |ui| {
                if let Some(keyword) = &keyword {
                    ui.strong(keyword);
                }
            });
            let shown = match keyword {
                Some(keyword) => format!("{keyword} {}", s.text),
                None => s.text.clone(),
            };
            let r = row.text(ui, egui::RichText::new(&s.text), TEXT);
            self.mark(ui, SEARCH, &shown, &r);
            row.cell(ui, |ui| {
                if self.button(ui, SEARCH, "Edit…").clicked() {
                    self.saved_open = Some(SavedEdit::new(i, s));
                }
                self.button(ui, SEARCH, "Remove").clicked()
            })
        });
        if !remove {
            return false;
        }
        if let Some(keyword) = &s.shortcut
            && !self.model.saved().users_of(i).is_empty()
        {
            self.confirm_remove = Some(keyword.clone());
            return false;
        }
        self.model.remove_saved(i);
        self.saved_open = None;
        true
    }

    /// The saved search open for editing, with Save and Cancel.
    fn saved_form(&mut self, ui: &mut egui::Ui) {
        let Some(edit) = &mut self.saved_open else {
            return;
        };
        let form = egui::Grid::new("saved-search")
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("Keyword");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut edit.keyword)
                            .hint_text("optional")
                            .desired_width(160.0),
                    );
                    ui.label(":");
                });
                ui.end_row();
                ui.label("Search");
                ui.add(egui::TextEdit::singleline(&mut edit.text).desired_width(360.0));
                ui.end_row();
                ui.label("Remember");
                ui.horizontal(|ui| {
                    ui.checkbox(&mut edit.columns, "Columns");
                    ui.checkbox(&mut edit.sort, "Sorting");
                });
                ui.end_row();
            });
        if std::mem::take(&mut edit.scroll) {
            form.response.scroll_to_me(Some(egui::Align::Center));
        }
        if let Some(refused) = &edit.refused {
            say::error(ui, refused);
        }
        let (mut save, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            save = ui.button("Save").clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if cancel {
            self.saved_open = None;
        } else if save {
            self.save_edit(false);
        }
    }

    /// Save in the form. Removing a keyword other saved searches use asks
    /// first, unless it is `confirmed`.
    fn save_edit(&mut self, confirmed: bool) {
        let Some(edit) = &mut self.saved_open else {
            return;
        };
        let i = edit.at;
        let Some(s) = self.model.saved().searches.get(i).cloned() else {
            self.saved_open = None;
            return;
        };
        let keyword = edit.keyword.trim();
        if !confirmed
            && keyword.is_empty()
            && let Some(old) = &s.shortcut
            && !self.model.saved().users_of(i).is_empty()
        {
            self.confirm_clear = Some(old.clone());
            return;
        }
        let changed = edit.text != s.text || keyword != s.shortcut.as_deref().unwrap_or_default();
        if changed
            && let Err(e) =
                self.model
                    .change_saved(i, &edit.text, (!keyword.is_empty()).then_some(keyword))
        {
            edit.refused = Some(e);
            return;
        }
        for (what, on, was) in [
            (model::Keep::Columns, edit.columns, s.keep_columns),
            (model::Keep::Sort, edit.sort, s.keep_sort),
        ] {
            if on != was {
                self.model.set_keep(i, what, on);
            }
        }
        self.saved_open = None;
    }

    /// The names of the saved searches that use saved search `i`.
    fn users_named(&self, i: usize) -> Vec<String> {
        let saved = self.model.saved();
        saved
            .users_of(i)
            .into_iter()
            .map(|j| match &saved.searches[j].shortcut {
                Some(n) => n.clone(),
                None => saved.searches[j].text.clone(),
            })
            .collect()
    }

    /// Removing a saved search others use, or its keyword: asks first,
    /// naming them.
    pub(super) fn confirm_remove(&mut self, ctx: &egui::Context) {
        if let Some(keyword) = self.confirm_remove.clone() {
            let Some(i) = self.model.saved().find(&keyword) else {
                self.confirm_remove = None;
                return;
            };
            let question = format!(
                "{keyword}: is used by {}. Once it is removed, it is searched for there as \
                 plain text. Remove it?",
                self.users_named(i).join(", ")
            );
            if let Some(yes) = ask(ctx, "Remove saved search", &question, "Remove") {
                if yes {
                    self.model.remove_saved(i);
                    self.saved_open = None;
                }
                self.confirm_remove = None;
            }
        }
        if let Some(keyword) = self.confirm_clear.clone() {
            let Some(i) = self.model.saved().find(&keyword) else {
                self.confirm_clear = None;
                return;
            };
            let question = format!(
                "{keyword}: is used by {}. Once the keyword is removed, it is searched for \
                 there as plain text. Remove the keyword?",
                self.users_named(i).join(", ")
            );
            if let Some(yes) = ask(ctx, "Remove keyword", &question, "Remove keyword") {
                self.confirm_clear = None;
                if yes {
                    self.save_edit(true);
                }
            }
        }
    }
}
