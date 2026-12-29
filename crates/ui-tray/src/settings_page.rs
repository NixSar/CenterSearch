//! The Settings page: a list of pages on the left, below a box that finds a
//! setting on any of them, and the open page beside it.

mod about;
mod commands;
mod indexing;
mod network;
mod pick;
mod plugins;
mod saved_searches;
mod shortcuts;
mod table;
pub(crate) use about::Updates;
pub(crate) use commands::CommandEdit;
pub(crate) use indexing::ShareSignInRow;
pub(crate) use network::TextKeyRow;
pub(crate) use pick::Picking;
pub(crate) use plugins::PluginsPage;
pub(crate) use saved_searches::SavedEdit;
pub(crate) use shortcuts::Keys;

use eframe::egui;
use ui_tray::appearance::{self, Accent, Theme};
use ui_tray::settings_find::{Finder, Mark};
use ui_tray::{model, say};

use crate::{Window, shell};

pub(crate) const GENERAL: &str = "General";
const INDEXING: &str = "Indexing";
pub(crate) const SEARCH: &str = "Search";
pub(crate) const PLUGINS: &str = "Plugins";
const NETWORK: &str = "Network";
const MENU: &str = "Right-click menu";
const ABOUT: &str = "About";

/// A page of Settings: its name in the list and what draws it.
type Page = (&'static str, fn(&mut Window, &mut egui::Ui));

const PAGES: [Page; 7] = [
    (GENERAL, Window::general),
    (INDEXING, Window::indexing),
    (SEARCH, Window::search_settings),
    (PLUGINS, Window::plugins),
    (NETWORK, Window::network),
    (MENU, Window::commands),
    (ABOUT, Window::about),
];

#[cfg(test)]
pub(crate) fn page_names() -> Vec<&'static str> {
    PAGES.iter().map(|p| p.0).collect()
}

/// The widest a page is drawn.
const PAGE_WIDTH: f32 = 1100.0;
/// The width of the list of pages, and the space beside it.
const LIST_WIDTH: f32 = 220.0;
const BESIDE_LIST: i8 = 48;
/// The least space at the left edge of the window.
const EDGE: f32 = 16.0;
/// Room for the scroll bar beside the page.
const SCROLL_BAR: f32 = 16.0;
/// Where values start: the width kept for their names.
const NAME_WIDTH: f32 = 280.0;
/// The least room for a value beside its name.
const VALUE_WIDTH: f32 = 200.0;

// The spaces below come on top of the 4 between all things on a page, and
// of the 3 a line keeps on each side.

/// The space between two options: 14.
pub(crate) fn gap(ui: &mut egui::Ui) {
    ui.add_space(10.0);
}

/// The line between two things that each have options, as two plugins, 16
/// from each.
fn between(ui: &mut egui::Ui) {
    ui.add_space(9.0);
    ui.separator();
    ui.add_space(9.0);
}

/// How far from the names the values stand: `at`, or right after the name
/// where the page is too narrow for that.
fn value_start(ui: &egui::Ui, at: f32) -> f32 {
    if ui.available_width() < at + VALUE_WIDTH {
        0.0
    } else {
        at
    }
}

/// How high a line with a button is.
fn line_height(ui: &egui::Ui) -> f32 {
    let button = ui.text_style_height(&egui::TextStyle::Button);
    let spacing = ui.spacing();
    (button + 2.0 * spacing.button_padding.y).max(spacing.interact_size.y)
}

/// Things side by side, their middles at one height: as high as a button,
/// also where there is none.
fn line<T>(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui) -> T) -> T {
    let usual = ui.spacing().interact_size.y;
    let height = line_height(ui);
    // The height a line starts with: what comes first is centered in it, and
    // so is a dropdown, which starts with the same height.
    ui.spacing_mut().interact_size.y = height;
    let given = ui.horizontal_wrapped(|ui| {
        ui.set_min_height(height);
        body(ui)
    });
    ui.spacing_mut().interact_size.y = usual;
    given.inner
}

/// The sizes, spaces and colors of the pages.
fn look(ui: &mut egui::Ui) {
    let visuals = appearance::settings(ui.visuals().clone());
    *ui.visuals_mut() = visuals;
    let style = ui.style_mut();
    for (kind, size) in [
        (egui::TextStyle::Body, 15.0),
        (egui::TextStyle::Button, 15.0),
        (egui::TextStyle::Heading, 24.0),
        (say::description_style(), 14.0),
    ] {
        let font = egui::FontId::proportional(size);
        style.text_styles.insert(kind, font);
    }
    style.spacing.icon_width = 18.0;
    style.spacing.icon_spacing = 9.0;
    style.spacing.button_padding = egui::vec2(10.0, 3.0);
    style.spacing.item_spacing = egui::vec2(10.0, 4.0);
}

/// The look of the list of pages.
fn in_list(ui: &mut egui::Ui) {
    ui.spacing_mut().button_padding.y = 6.0;
    // An edge that is not drawn still counts for the size.
    ui.visuals_mut().widgets.inactive.bg_stroke = egui::Stroke::NONE;
}

/// Finding a setting: every option a page draws goes through one of these
/// with its label, so "Find a setting" finds what is drawn.
impl Window {
    /// The highlight around an option that matches, and the scroll to the
    /// current match. On a page that is not open, the current match opens
    /// the page.
    fn mark(&mut self, ui: &egui::Ui, page: &'static str, label: &str, r: &egui::Response) {
        let Mark { matched, current } = self.finder.option(page, label);
        if !matched {
            return;
        }
        if page != self.settings_page {
            if current && self.finder.scroll_waits() {
                self.open_page = Some(page);
            }
            return;
        }
        ui.painter().rect_stroke(
            r.rect.expand(2.0),
            3.0,
            egui::Stroke::new(1.5_f32, ui.visuals().selection.stroke.color),
            egui::StrokeKind::Outside,
        );
        if current && self.finder.take_scroll() {
            r.scroll_to_me(Some(egui::Align::Center));
        }
    }

    pub(crate) fn tick(
        &mut self,
        ui: &mut egui::Ui,
        page: &'static str,
        value: &mut bool,
        label: &str,
    ) -> egui::Response {
        let r = ui.checkbox(value, label);
        self.mark(ui, page, label, &r);
        r
    }

    pub(crate) fn button(
        &mut self,
        ui: &mut egui::Ui,
        page: &'static str,
        label: &str,
    ) -> egui::Response {
        let r = ui.button(label);
        self.mark(ui, page, label, &r);
        r
    }

    /// The label of a text box, a dropdown or a list row.
    fn name(&mut self, ui: &mut egui::Ui, page: &'static str, label: &str) {
        let r = ui.label(label);
        self.mark(ui, page, label, &r);
    }

    /// A row of a named value: its name, and what is chosen beside it. The
    /// values of a page stand below each other.
    fn row<T>(
        &mut self,
        ui: &mut egui::Ui,
        page: &'static str,
        label: &str,
        value: impl FnOnce(&mut Self, &mut egui::Ui) -> T,
    ) -> T {
        self.row_at(ui, NAME_WIDTH, page, label, value)
    }

    /// The same with the values this far from the names.
    fn row_at<T>(
        &mut self,
        ui: &mut egui::Ui,
        at: f32,
        page: &'static str,
        label: &str,
        value: impl FnOnce(&mut Self, &mut egui::Ui) -> T,
    ) -> T {
        let at = value_start(ui, at);
        line(ui, |ui| {
            let from = ui.cursor().min.x;
            self.name(ui, page, label);
            ui.add_space((from + at - ui.cursor().min.x).max(0.0));
            value(self, ui)
        })
    }

    /// Settings that belong together, under their title and a line.
    fn group(
        &mut self,
        ui: &mut egui::Ui,
        page: &'static str,
        title: &str,
        body: impl FnOnce(&mut Self, &mut egui::Ui),
    ) {
        let heading = ui.label(egui::RichText::new(title).size(18.0).strong());
        self.mark(ui, page, title, &heading);
        ui.separator();
        ui.add_space(9.0);
        body(self, ui);
        // 36 to the next title.
        ui.add_space(32.0);
    }

    /// Remembers the setting the next request belongs to: a refusal shows
    /// under it.
    fn asks_at(&mut self, setting: impl Into<String>) {
        self.asked_at = setting.into();
    }

    /// What the service refused, under the setting it belongs to.
    fn refusal(&self, ui: &mut egui::Ui, setting: &str) {
        if self.asked_at == setting
            && let Some(m) = &self.model.message
        {
            say::error(ui, m);
        }
    }

    /// A page that needs the service: without it, why it is empty.
    fn needs_service(&self, ui: &mut egui::Ui) -> bool {
        let there = self.model.status.is_some();
        if !there {
            say::warning(
                ui,
                "These settings appear once CenterSearch is connected to its service.",
            );
        }
        !there
    }

    /// The "Find a setting" box and the list of pages below it.
    fn page_list(&mut self, ui: &mut egui::Ui) {
        let mut text = self.finder.text().to_owned();
        let r = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("Find a setting")
                .desired_width(f32::INFINITY),
        );
        let (enter, escape) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::Enter),
                i.key_pressed(egui::Key::Escape),
            )
        });
        // Escape clears from the box, and from the page while no other box
        // has the keys.
        let nothing_focused = ui.memory(|m| m.focused().is_none());
        if escape && (r.has_focus() || r.lost_focus() || nothing_focused) {
            text.clear();
        }
        self.finder.set_text(&text);
        if r.lost_focus() && enter {
            self.finder.next();
            r.request_focus();
        }
        if self.finder.no_match() {
            ui.label("No setting found");
        }
        ui.add_space(6.0);
        ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
            in_list(ui);
            for (title, _) in PAGES {
                let open = self.settings_page == title;
                if ui.selectable_label(open, title).clicked() {
                    self.settings_page = title;
                    self.page_top = true;
                }
            }
        });
    }

    /// Settings was closed: passwords typed and not used are wiped.
    pub(crate) fn forget_typed(&mut self) {
        self.text_key = None;
        self.plugins_page = PluginsPage::default();
    }

    pub(crate) fn settings_page(&mut self, ui: &mut egui::Ui) {
        // "Find a setting" starts empty each time Settings opens.
        if !self.settings_shown {
            self.settings_shown = true;
            self.finder = Finder::default();
            self.shortcut_capture = None;
            self.asked_at.clear();
        }
        self.capture_shortcut(ui.ctx());
        look(ui);
        let margin = |left, right| egui::Margin {
            left,
            right,
            top: 16,
            bottom: 8,
        };
        let taken = LIST_WIDTH + f32::from(BESIDE_LIST) + PAGE_WIDTH + SCROLL_BAR;
        let edge = ((ui.available_width() - taken) / 2.0).max(EDGE);
        egui::Panel::left("settings-pages")
            .resizable(false)
            .show_separator_line(false)
            .frame(egui::Frame::new().inner_margin(margin(0, 0)))
            .exact_size(edge + LIST_WIDTH)
            .show_inside(ui, |ui| {
                say::indented(ui, edge, |ui| self.page_list(ui));
            });
        let mut area = egui::ScrollArea::vertical()
            .id_salt(self.settings_page)
            .auto_shrink([false, false]);
        if std::mem::take(&mut self.page_top) {
            area = area.vertical_scroll_offset(0.0);
        }
        self.finder.begin_page();
        let frame = egui::Frame::new().inner_margin(margin(BESIDE_LIST, 0));
        egui::CentralPanel::default()
            .frame(frame)
            .show_inside(ui, |ui| {
                area.show(ui, |ui| {
                    ui.set_max_width((ui.available_width() - SCROLL_BAR).min(PAGE_WIDTH));
                    for note in &self.notes {
                        say::error(ui, note);
                    }
                    if let Some(notice) = &self.model.notice {
                        say::warning(ui, notice);
                    }
                    // A refusal of something asked for outside Settings.
                    self.refusal(ui, "");
                    for (title, draw) in PAGES {
                        if title == self.settings_page {
                            ui.label(egui::RichText::new(title).heading().strong());
                            ui.add_space(20.0);
                            draw(self, ui);
                        } else if !self.finder.text().is_empty() {
                            // Drawn unseen, so its settings are found too, and
                            // far outside, where nothing takes a click.
                            let unseen = egui::UiBuilder::new()
                                .id_salt(title)
                                .invisible()
                                .max_rect(ui.max_rect().translate(egui::vec2(-1e5, 0.0)));
                            draw(self, &mut ui.new_child(unseen));
                        }
                    }
                });
            });
        self.finder.end_page();
        if let Some(page) = self.open_page.take() {
            self.settings_page = page;
            self.finder.scroll_again();
            ui.ctx().request_repaint();
        }
        self.confirm_remove(ui.ctx());
        self.plugins_questions(ui.ctx());
    }

    /// Applied at once; saved with `window.toml`. Needs no service.
    fn general(&mut self, ui: &mut egui::Ui) {
        for p in [&self.file_problem, &self.file_write_problem]
            .into_iter()
            .flatten()
        {
            say::error(ui, p);
        }
        self.group(ui, GENERAL, "Appearance", |s, ui| {
            s.row(ui, GENERAL, "Theme", |s, ui| {
                egui::ComboBox::from_id_salt("theme")
                    .selected_text(s.theme.name())
                    .show_ui(ui, |ui| {
                        for t in Theme::ALL {
                            ui.selectable_value(&mut s.theme, t, t.name());
                        }
                    });
            });
            gap(ui);
            s.row(ui, GENERAL, "Accent color", |s, ui| {
                egui::ComboBox::from_id_salt("accent")
                    .selected_text(s.accent.name())
                    .show_ui(ui, |ui| {
                        for a in Accent::ALL {
                            ui.selectable_value(&mut s.accent, a, a.name());
                        }
                    });
            });
        });
        self.group(ui, GENERAL, "Start", |s, ui| {
            let mut start = s.start_with_system;
            let label = "Start CenterSearch with the system";
            if s.tick(ui, GENERAL, &mut start, label).changed() {
                s.start_with_system = start;
            }
            gap(ui);
            let mut in_tray = s.start_in_tray;
            ui.add_enabled_ui(s.start_with_system, |ui| {
                let label = "Start in the tray";
                if s.tick(ui, GENERAL, &mut in_tray, label).changed() {
                    s.start_in_tray = in_tray;
                }
            });
        });
        self.group(ui, GENERAL, "Window", |s, ui| {
            let mut remember = s.remember;
            let label = "Remember window size and position";
            if s.tick(ui, GENERAL, &mut remember, label).changed() {
                s.remember = remember;
                shell::center_on_show(!s.remember);
            }
            gap(ui);
            s.shortcuts(ui);
            gap(ui);
            s.preview_shortcut(ui);
            gap(ui);
            s.history_shortcut(ui);
        });
    }

    /// Applied at once: the search shown runs again. Saved with
    /// `window.toml` and `searches.toml`. Needs no service.
    fn search_settings(&mut self, ui: &mut egui::Ui) {
        self.group(ui, SEARCH, "Results", |s, ui| {
            let mut offline = s.model.offline();
            let label = "Show files on disconnected drives";
            if s.tick(ui, SEARCH, &mut offline, label).changed() {
                s.model.set_offline(offline);
            }
            say::tick_explanation(
                ui,
                "Includes USB drives, other removable drives and network folders.",
            );
        });
        self.group(ui, SEARCH, "Search history", Self::history_settings);
        self.group(ui, SEARCH, "Saved searches", Self::saved_searches);
    }

    fn connected(&self) -> bool {
        self.model.connection == model::Connection::Connected
    }
}

/// A question with a yes button and Cancel: `Some(true)` for yes,
/// `Some(false)` for Cancel or Escape, `None` while unanswered.
pub(crate) fn ask(ctx: &egui::Context, title: &str, question: &str, yes: &str) -> Option<bool> {
    let mut answer = None;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .show(ctx, |ui| {
            ui.label(question);
            ui.horizontal(|ui| {
                if ui.button(yes).clicked() {
                    answer = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    answer = Some(false);
                }
            });
        });
    let escape = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
    if escape { Some(false) } else { answer }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_stands_level_with_its_button_and_lines_are_equally_high() {
        let ctx = egui::Context::default();
        let mut found = Vec::new();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            look(ui);
            let top = ui.cursor().min.y;
            let (name, button) = line(ui, |ui| (ui.label("Theme").rect, ui.button("Dark").rect));
            let middle = ui.cursor().min.y;
            let (label, choice) = line(ui, |ui| {
                let choice = egui::ComboBox::from_id_salt("theme").selected_text("Dark");
                (
                    ui.label("Theme").rect,
                    choice.show_ui(ui, |_| ()).response.rect,
                )
            });
            let off = label.center().y - choice.center().y;
            assert!(off.abs() < 0.6, "{label} {choice}");
            let third = ui.cursor().min.y;
            line(ui, |ui| ui.label("None"));
            found = vec![(name, button)];
            assert!(
                (name.center().y - button.center().y).abs() < 0.6,
                "{found:?}"
            );
            let (first, second) = (middle - top, ui.cursor().min.y - third);
            assert!((first - second).abs() < 0.6, "{first} {second}");
        });
        assert!(!found.is_empty());
    }

    #[test]
    fn a_page_in_the_list_keeps_its_size_under_the_mouse() {
        let ctx = egui::Context::default();
        let mut sizes = Vec::new();
        for at in [500.0, 5.0, 5.0] {
            let input = egui::RawInput {
                events: vec![egui::Event::PointerMoved(egui::pos2(at, at))],
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                look(ui);
                in_list(ui);
                sizes.push(ui.selectable_label(false, "Indexing").rect.size());
            });
        }
        let (away, under) = (sizes[0], sizes[sizes.len() - 1]);
        assert!((away - under).length() < 0.1, "{away} {under}");
    }
}
