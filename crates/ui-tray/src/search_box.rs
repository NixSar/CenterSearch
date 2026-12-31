//! The search box: the text, the x that clears it, the star and the "?"
//! beside it, the grey completion from the history, and what the arrow
//! keys, Enter and Escape do in it.

use eframe::egui::{
    self, EventFilter, Id, Key, Margin, Modifiers, Rect, TextEdit,
    text::{CCursor, CCursorRange},
    vec2,
};

use crate::history::{History, Recall};
use crate::icons::{self, Icon};

/// The keys the window gives the search box before the results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Press {
    Up,
    /// Up again and again, from a key that is held down.
    HeldUp,
    Down,
    Enter,
    Escape,
}

/// What a key did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The key is the results'.
    Results,
    /// From the first result back to the search box: none is selected.
    Leave,
    /// This text goes into the box while stepping through the history.
    Put(String),
    /// This search was picked from the list.
    Run(String),
    /// The window hides.
    Hide,
    Nothing,
}

/// What the box gets the keyboard for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    /// Its whole text is selected.
    All,
    /// The cursor is at the end.
    End,
}

/// What happened in the box in one frame.
pub struct Shown {
    pub changed: Option<String>,
    pub star: bool,
    /// The "?" was clicked.
    pub help: bool,
    pub rect: Rect,
}

#[derive(Debug, Default)]
pub struct SearchBox {
    recall: Option<Recall>,
    /// A click in the box opened the list under it, and nothing has closed
    /// it since.
    opened: bool,
    /// The line of that list the arrow keys are on.
    picked: Option<usize>,
}

/// The id of the x in the box.
const CLEAR: &str = "search-box-clear";
/// The room for it at the right end.
const CLEAR_ROOM: i8 = 26;

pub fn id() -> Id {
    Id::new("search-box")
}

impl SearchBox {
    /// The icons drawn beside the box: the star and the "?".
    const ICONS: usize = 2;

    /// How wide the box is when its own icons and `others` more fill the
    /// rest of the row.
    pub fn width(ui: &egui::Ui, others: usize) -> f32 {
        let icon = icons::BUTTON + ui.spacing().item_spacing.x;
        (ui.available_width() - (Self::ICONS + others) as f32 * icon).max(100.0)
    }

    /// Whether the last searches are listed under the box.
    pub fn list_open(&self, text: &str, history: &History) -> bool {
        text.trim().is_empty() && self.opened && !history.is_empty()
    }

    pub fn picked(&self) -> Option<usize> {
        self.picked
    }

    /// A line of the list was removed: none is picked.
    pub fn unpick(&mut self) {
        self.picked = None;
    }

    /// The list is closed, and stepping through the history is over.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// A key pressed with `text` in the box; `row`: the selected result;
    /// `list`: how many searches the list on screen holds, 0 without one.
    pub fn press(
        &mut self,
        key: Press,
        text: &str,
        row: Option<u32>,
        list: usize,
        history: &History,
    ) -> Outcome {
        let picked = self.picked.filter(|_| list > 0);
        if row.is_some() {
            // Among the results stepping through the history is over.
            self.recall = None;
        }
        match key {
            // On its way up from the results it stops in the box; the
            // history begins only when Up is pressed anew.
            Press::HeldUp if row.is_none() && self.recall.is_none() => {
                self.picked = picked.and_then(|i| i.checked_sub(1));
                Outcome::Nothing
            }
            Press::Escape if list > 0 => {
                self.opened = false;
                self.picked = None;
                Outcome::Nothing
            }
            Press::Escape => Outcome::Hide,
            Press::Enter => {
                self.recall = None;
                let picked = self.picked.take().filter(|_| list > 0);
                match picked.and_then(|i| history.entries().get(i)) {
                    Some(e) => Outcome::Run(e.text.clone()),
                    None => Outcome::Results,
                }
            }
            Press::Down if list > 0 => {
                self.picked = Some(self.picked.map_or(0, |i| (i + 1).min(list - 1)));
                Outcome::Nothing
            }
            Press::Down => match self.recall.take().filter(|_| row.is_none()) {
                None => Outcome::Results,
                Some(recall) => match recall.newer() {
                    Ok(recall) => {
                        let text = recall.text().to_owned();
                        self.recall = Some(recall);
                        Outcome::Put(text)
                    }
                    Err(typed) => Outcome::Put(typed),
                },
            },
            Press::Up | Press::HeldUp => match (row, picked) {
                (Some(0), _) => Outcome::Leave,
                (Some(_), _) => Outcome::Results,
                (None, Some(i)) => {
                    self.picked = i.checked_sub(1);
                    Outcome::Nothing
                }
                (None, None) => {
                    match &mut self.recall {
                        Some(recall) => recall.older(),
                        None => self.recall = Recall::begin(history, text),
                    }
                    match &self.recall {
                        Some(recall) => Outcome::Put(recall.text().to_owned()),
                        None => Outcome::Nothing,
                    }
                }
            },
        }
    }

    /// Draws the box, `width` wide, then its star and the "?" as the next
    /// icons of the row. `lit`: the text is a saved search; `help`: the quick
    /// reference is open.
    #[expect(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        width: f32,
        text: &str,
        history: &History,
        lit: bool,
        help: bool,
        focus: Option<Focus>,
    ) -> Shown {
        let id = id();
        let mut now = text.to_owned();
        let taken = self.take_completion(ui, &now, history);
        if let Some(whole) = &taken {
            now.clone_from(whole);
            set_cursor(ui.ctx(), id, &now, Focus::End);
        }
        let output = TextEdit::singleline(&mut now)
            .id(id)
            .hint_text("Search file and folder names")
            .margin(Margin {
                left: 6,
                right: CLEAR_ROOM,
                top: 4,
                bottom: 4,
            })
            .desired_width(width)
            .show(ui);
        let response = &output.response;
        let rect = response.rect;
        let mut changed = taken.is_some() || response.changed();
        let mut focus = focus;
        let mut clicked = response.clicked();
        if !now.is_empty() {
            let center = rect.right_center() - vec2(f32::from(CLEAR_ROOM) / 2.0, 0.0);
            let clear = Id::new(CLEAR);
            let x = icons::small(ui, clear, center, Icon::Remove, "Clear", false);
            if x.hovered() {
                ui.ctx().set_cursor_icon(egui::CursorIcon::Default);
            }
            if x.clicked() {
                now.clear();
                changed = true;
                clicked = true;
                focus = Some(Focus::End);
            }
        }
        if changed {
            self.recall = None;
        }
        if clicked {
            self.opened = true;
        }
        if !now.trim().is_empty() || clicked_outside(ui, rect) {
            self.opened = false;
            self.picked = None;
        }
        if let Some(focus) = focus {
            response.request_focus();
            set_cursor(ui.ctx(), id, &now, focus);
        }
        // The completion of what the box holds now.
        let rest = self.offered(ui, &now, history).map(|(_, rest)| rest);
        if let Some(rest) = rest {
            // Tab is the box's while something can be taken with it.
            ui.memory_mut(|m| {
                m.set_focus_lock_filter(
                    id,
                    EventFilter {
                        tab: true,
                        horizontal_arrows: true,
                        vertical_arrows: true,
                        escape: false,
                    },
                );
            });
            ui.painter().with_clip_rect(output.text_clip_rect).text(
                output.galley_pos + vec2(output.galley.rect.right(), 0.0),
                egui::Align2::LEFT_TOP,
                rest,
                egui::TextStyle::Body.resolve(ui.style()),
                ui.visuals().weak_text_color(),
            );
        }
        let star = if now.trim().is_empty() {
            // Its place is kept: the row stays as it is while typing.
            ui.allocate_space(egui::Vec2::splat(icons::BUTTON));
            false
        } else {
            let name = if lit {
                "Saved: edit it"
            } else {
                "Save this search"
            };
            icons::button(ui, Icon::Star { filled: lit }, name, false).clicked()
        };
        let name = "Quick reference: how to search";
        let help = icons::button(ui, Icon::Help, name, help).clicked();
        Shown {
            changed: changed.then_some(now),
            star,
            help,
            rect,
        }
    }

    /// Tab, or the right arrow key, while a completion is offered.
    fn take_completion(&self, ui: &egui::Ui, text: &str, history: &History) -> Option<String> {
        let (whole, _) = self.offered(ui, text, history)?;
        // Shift+Tab goes back; Shift and an arrow select.
        let pressed = ui.input_mut(|i| {
            i.modifiers.is_none()
                && (i.consume_key(Modifiers::NONE, Key::Tab)
                    || i.consume_key(Modifiers::NONE, Key::ArrowRight))
        });
        pressed.then(|| whole.to_owned())
    }

    /// What completes `text`, while the box has the keyboard with the
    /// cursor at the end and the history is not stepped through.
    fn offered<'h>(
        &self,
        ui: &egui::Ui,
        text: &str,
        history: &'h History,
    ) -> Option<(&'h str, &'h str)> {
        let id = id();
        if self.recall.is_some() || !ui.memory(|m| m.has_focus(id)) {
            return None;
        }
        let cursor = TextEdit::load_state(ui.ctx(), id)?.cursor.char_range()?;
        (cursor.is_empty() && cursor.primary.index == text.chars().count())
            .then(|| history.complete(text))
            .flatten()
    }
}

/// A mouse button went down beside the box, or in another window. What is
/// open over the window, the list and its menu, does not count.
fn clicked_outside(ui: &egui::Ui, search_box: Rect) -> bool {
    let (focused, pressed) = ui.input(|i| {
        let at = i.pointer.interact_pos();
        (i.focused, at.filter(|_| i.pointer.any_pressed()))
    });
    let beside = pressed.is_some_and(|at| {
        let over = ui.ctx().layer_id_at(at);
        !search_box.contains(at) && over.is_none_or(|l| l.order == egui::Order::Background)
    });
    beside || !focused
}

/// Whether text in the box is selected while it has the keyboard.
pub fn has_selection(ctx: &egui::Context) -> bool {
    let id = id();
    let range = || TextEdit::load_state(ctx, id)?.cursor.char_range();
    ctx.memory(|m| m.has_focus(id)) && range().is_some_and(|r| !r.is_empty())
}

/// Leaves the cursor where it is and selects nothing.
pub fn deselect(ctx: &egui::Context) {
    if let Some(mut state) = TextEdit::load_state(ctx, id())
        && let Some(range) = state.cursor.char_range()
    {
        let at = CCursorRange::one(range.primary);
        state.cursor.set_char_range(Some(at));
        state.store(ctx, id());
    }
}

/// Puts the cursor of the box holding `text`.
fn set_cursor(ctx: &egui::Context, id: Id, text: &str, focus: Focus) {
    if let Some(mut state) = TextEdit::load_state(ctx, id) {
        let end = CCursor::new(text.chars().count());
        state.cursor.set_char_range(Some(match focus {
            Focus::All => CCursorRange::two(CCursor::new(0), end),
            Focus::End => CCursorRange::one(end),
        }));
        state.store(ctx, id);
    }
}

#[cfg(test)]
#[path = "search_box_tests.rs"]
mod tests;
