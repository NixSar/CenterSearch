//! The searches made before on screen: the list under the empty search box
//! and the history pane.

use eframe::egui::{
    self, Align2, FontId, Id, Key, Modifiers, Order, Pos2, Rect, Sense, TextEdit, TextStyle, Vec2,
    pos2, vec2,
};

use crate::history::{Entry, History, LISTED};
use crate::icons::{self, Icon};
use crate::{format, keys, say};

/// What was chosen in either.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Did {
    Run(String),
    /// Save it, or, when it is saved, open the saved search for editing.
    Save(String),
    Remove(String),
    ShowAll,
    Clear,
    /// Escape in the pane: back to the search box.
    Leave,
}

/// Room for one icon at the end of a line.
const ICON_ROOM: f32 = icons::SIZE + 6.0;

/// How one line is drawn.
struct Line<'a> {
    text: &'a str,
    /// Shown at its end.
    time: &'a str,
    /// The text is a saved search.
    saved: bool,
    /// The line has a star.
    star: bool,
    picked: bool,
}

/// One search: a click runs it, a right click offers to save it, × removes
/// it.
fn line(ui: &mut egui::Ui, id: Id, l: &Line) -> Option<Did> {
    let font = TextStyle::Body.resolve(ui.style());
    let size = vec2(ui.available_width(), line_height(ui));
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let response = ui.interact(rect, id, Sense::click());
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, l.picked, l.text)
    });
    let visuals = ui.visuals();
    if l.picked {
        ui.painter()
            .rect_filled(rect, 2.0, visuals.selection.bg_fill);
    } else if response.hovered() {
        ui.painter()
            .rect_filled(rect, 2.0, visuals.widgets.hovered.weak_bg_fill);
    }
    let weak = visuals.weak_text_color();
    let color = visuals.text_color();
    let mut did = None;
    let mut right = rect.right() - 2.0;
    let mut icon = |ui: &egui::Ui, icon: Icon, name: &str| {
        let center = pos2(right - ICON_ROOM / 2.0, rect.center().y);
        right -= ICON_ROOM;
        let lit = icon == Icon::Star { filled: true };
        icons::small(ui, id.with(name), center, icon, name, lit).clicked()
    };
    if icon(ui, Icon::Remove, "Remove from history") {
        did = Some(Did::Remove(l.text.to_owned()));
    }
    let (name, menu) = if l.saved {
        ("Saved: edit it", "Edit saved search…")
    } else {
        ("Save this search", "Save search…")
    };
    if l.star && icon(ui, Icon::Star { filled: l.saved }, name) {
        did = Some(Did::Save(l.text.to_owned()));
    }
    if !l.time.is_empty() {
        let small = FontId::proportional(font.size - 2.0);
        let at = pos2(right - 4.0, rect.center().y);
        let drawn = ui
            .painter()
            .text(at, Align2::RIGHT_CENTER, l.time, small, weak);
        right = drawn.left();
    }
    // Cut with "…" where it does not fit.
    let left = rect.left() + 6.0;
    let mut job = egui::text::LayoutJob::simple_singleline(l.text.to_owned(), font, color);
    job.wrap = egui::text::TextWrapping::truncate_at_width((right - left - 6.0).max(0.0));
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    let cut = galley.elided;
    let at = pos2(left, rect.center().y - galley.size().y / 2.0);
    ui.painter().galley(at, galley, color);
    let response = if cut {
        response.on_hover_text(l.text)
    } else {
        response
    };
    if response.clicked() {
        did = Some(Did::Run(l.text.to_owned()));
    }
    response.context_menu(|ui| {
        if ui.button(menu).clicked() {
            did = Some(Did::Save(l.text.to_owned()));
        }
    });
    did
}

fn line_height(ui: &egui::Ui) -> f32 {
    (ui.text_style_height(&TextStyle::Body) + 6.0).max(icons::SIZE + 4.0)
}

/// How many lines of the last searches fit between `top` and the window's
/// bottom, with "Show all history" below them.
pub fn fitting(ui: &egui::Ui, top: f32) -> usize {
    let room = ui.ctx().content_rect().bottom() - top - ui.spacing().interact_size.y - 28.0;
    ((room / line_height(ui)).max(0.0) as usize).min(LISTED)
}

/// The last `count` searches at `at`, under the empty search box.
pub fn list(
    ctx: &egui::Context,
    at: Pos2,
    width: f32,
    history: &History,
    count: usize,
    picked: Option<usize>,
    saved: &dyn Fn(&str) -> bool,
) -> Option<Did> {
    let mut did = None;
    egui::Area::new(Id::new("last-searches"))
        .order(Order::Foreground)
        .fixed_pos(at)
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_width(width - 14.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                for (i, e) in history.entries().iter().take(count).enumerate() {
                    let l = Line {
                        text: &e.text,
                        time: "",
                        saved: saved(&e.text),
                        star: false,
                        picked: picked == Some(i),
                    };
                    did = line(ui, Id::new(("last-search", &e.text)), &l).or(did.take());
                }
                ui.add_space(4.0);
                if ui.link("Show all history").clicked() {
                    did = Some(Did::ShowAll);
                }
            });
        });
    did
}

/// Local time, for the days and the times of the searches.
pub struct Clock<'a> {
    pub now: i64,
    /// Seconds to add to UTC at that moment.
    pub offset_at: &'a dyn Fn(i64) -> i64,
}

impl Clock<'_> {
    fn day(&self, at: i64) -> i64 {
        (at + (self.offset_at)(at)).div_euclid(86_400)
    }

    /// "Today", "Yesterday" or the date.
    fn heading(&self, at: i64) -> String {
        match self.day(self.now) - self.day(at) {
            0 => "Today".into(),
            1 => "Yesterday".into(),
            _ => self.date(at).chars().take(10).collect(),
        }
    }

    fn time(&self, at: i64) -> String {
        self.date(at).chars().skip(11).collect()
    }

    fn date(&self, at: i64) -> String {
        format::date(at, (self.offset_at)(at))
    }
}

/// The pane's filter field and the line the arrow keys are on.
#[derive(Debug, Default)]
pub struct Pane {
    filter: String,
    /// By its text: the lines move when a search is added or removed.
    picked: Option<String>,
    /// The filter field takes the keyboard.
    focus: bool,
    has_focus: bool,
    /// The filter field itself has it.
    typing: bool,
    /// The scroll offset and visible height, from the last frame.
    view: (f32, f32),
}

/// A line of the pane: a day, or the search with this number.
enum Part {
    Day(String),
    Search(usize),
}

impl Pane {
    /// Opened: the filter field takes the keyboard.
    pub fn open(&mut self) {
        *self = Self {
            focus: true,
            ..Self::default()
        };
    }

    /// The keyboard is the pane's: the results and the search box leave
    /// the keys to it.
    pub fn has_focus(&self) -> bool {
        self.has_focus
    }

    /// The pane is not on screen.
    pub fn closed(&mut self) {
        self.has_focus = false;
        self.typing = false;
    }

    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        history: &History,
        clock: &Clock,
        saved: &dyn Fn(&str) -> bool,
    ) -> Option<Did> {
        ui.add_space(4.0);
        if !history.keep() {
            self.closed();
            ui.strong("Search history");
            ui.label("Search history is turned off.");
            say::explanation(ui, "Turn it on in Settings > Search.");
            return None;
        }
        // An open menu has the keys.
        let menu = egui::Popup::is_any_open(ui.ctx());
        let escape = self.has_focus
            && !menu
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let (moved, enter) = if self.typing && !menu {
            ui.input_mut(|i| {
                let mut key = |k| i.consume_key(Modifiers::NONE, k);
                let moves = [
                    (Key::ArrowUp, keys::Move::Up),
                    (Key::ArrowDown, keys::Move::Down),
                    (Key::PageUp, keys::Move::PageUp),
                    (Key::PageDown, keys::Move::PageDown),
                ];
                let moved = moves.into_iter().find(|(k, _)| key(*k)).map(|(_, m)| m);
                (moved, key(Key::Enter))
            })
        } else {
            (None, false)
        };
        ui.strong("Search history");
        let typed = ui.add(
            TextEdit::singleline(&mut self.filter)
                .id(Id::new("history-filter"))
                .hint_text("Find a search")
                .desired_width(f32::INFINITY),
        );
        if std::mem::take(&mut self.focus) {
            typed.request_focus();
        }
        self.typing = typed.has_focus() && !escape;
        self.has_focus = self.typing;
        if typed.changed() {
            self.picked = None;
        }
        if escape {
            return Some(Did::Leave);
        }
        let found = history.holding(&self.filter);
        let count = found.len() as u32;
        let step = line_height(ui);
        let mut follow = false;
        if let Some(m) = moved {
            let page = keys::page_rows(self.view.1, step);
            let is_it = |e: &&Entry| Some(&e.text) == self.picked.as_ref();
            let from = found.iter().position(is_it).map(|i| i as u32);
            let to = keys::moved(from, m, count, page);
            self.picked = to.map(|i| found[i as usize].text.clone());
            follow = true;
        }
        let is_it = |p: &String| found.iter().any(|e| e.text == *p);
        self.picked = self.picked.take().filter(is_it);
        let mut did = enter.then(|| self.picked.clone().map(Did::Run)).flatten();
        let bottom = ui.spacing().interact_size.y + 14.0;
        let height = (ui.available_height() - bottom).max(step);
        if found.is_empty() {
            ui.allocate_ui(Vec2::new(ui.available_width(), height), |ui| {
                ui.set_min_height(height);
                ui.weak(if history.is_empty() {
                    "No searches yet."
                } else {
                    "No search found."
                });
            });
        } else {
            did = self
                .lines(ui, &found, clock, saved, height, follow)
                .or(did.take());
        }
        ui.separator();
        if ui
            .add_enabled(!history.is_empty(), egui::Button::new("Clear history"))
            .clicked()
        {
            did = Some(Did::Clear);
        }
        // Tab can have gone on to a line, an icon or the button.
        self.has_focus = self.typing || self.holds_focus(ui);
        did
    }

    /// Whether what has the keyboard is drawn in the pane.
    fn holds_focus(&self, ui: &egui::Ui) -> bool {
        let Some(id) = ui.memory(|m| m.focused()) else {
            return false;
        };
        let pane = ui.max_rect();
        ui.ctx()
            .read_response(id)
            .is_some_and(|r| r.layer_id == ui.layer_id() && pane.contains(r.rect.center()))
    }

    fn lines(
        &mut self,
        ui: &mut egui::Ui,
        found: &[&Entry],
        clock: &Clock,
        saved: &dyn Fn(&str) -> bool,
        height: f32,
        follow: bool,
    ) -> Option<Did> {
        let step = line_height(ui);
        let mut parts = Vec::with_capacity(found.len() + 8);
        let mut day = None;
        for (i, e) in found.iter().enumerate() {
            let on = clock.day(e.at);
            if day.replace(on) != Some(on) {
                parts.push(Part::Day(clock.heading(e.at)));
            }
            parts.push(Part::Search(i));
        }
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut area = egui::ScrollArea::vertical()
            .id_salt("history-lines")
            .auto_shrink([false, false])
            .max_height(height);
        let row = parts.iter().position(
            |p| matches!(p, Part::Search(i) if Some(&found[*i].text) == self.picked.as_ref()),
        );
        if follow
            && let Some(row) = row
            && let Some(offset) = keys::scroll_to(row as u32, step, self.view.0, self.view.1)
        {
            area = area.vertical_scroll_offset(offset);
        }
        let mut did = None;
        let output = area.show_rows(ui, step, parts.len(), |ui, range| {
            for part in &parts[range] {
                match part {
                    Part::Day(name) => {
                        let size = vec2(ui.available_width(), step);
                        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                        day_line(ui, rect, name);
                    }
                    Part::Search(i) => {
                        let e = found[*i];
                        let l = Line {
                            text: &e.text,
                            time: &clock.time(e.at),
                            saved: saved(&e.text),
                            star: true,
                            picked: self.picked.as_ref() == Some(&e.text),
                        };
                        did = line(ui, Id::new(("history-line", &e.text)), &l).or(did.take());
                    }
                }
            }
        });
        self.view = (output.state.offset.y, output.inner_rect.height());
        did
    }
}

fn day_line(ui: &egui::Ui, rect: Rect, name: &str) {
    ui.painter().text(
        rect.left_center(),
        Align2::LEFT_CENTER,
        name,
        TextStyle::Body.resolve(ui.style()),
        ui.visuals().weak_text_color(),
    );
}

#[cfg(test)]
#[path = "history_view_tests.rs"]
mod tests;
