//! Help: the topics on the left, below a box that finds words in them, and
//! the open topic beside it.

use eframe::egui::{self, Key, Modifiers};
use ui_tray::help::{self, Item, Topic};
use ui_tray::help_view::{self, Chosen};

use crate::{Focus, Window, preview_text, search_box};

#[derive(Default)]
pub(crate) struct Help {
    /// The page is open.
    pub open: bool,
    /// The quick reference under the search box is open.
    pub quick: bool,
    /// Read when they open first; the topics again when a shortcut changed.
    quick_items: Vec<Item>,
    topics: Vec<Topic>,
    keys: help::Keys,
    topic: usize,
    find: String,
    /// The box takes the keyboard.
    focus: bool,
    /// The topic starts at its top.
    top: bool,
}

impl Window {
    /// Neither Settings nor Help is in place of the search.
    pub(crate) fn on_search(&self) -> bool {
        !self.model.in_settings() && !self.help.open
    }

    /// Opens Help, at the topic of this name in Settings if one is given.
    pub(crate) fn open_help(&mut self, page: Option<&str>) {
        self.read_help();
        if let Some(page) = page {
            let mut topics = self.help.topics.iter();
            let at = topics.position(|t| t.group == "Settings" && t.title == page);
            self.help.topic = at.unwrap_or(0);
        }
        self.help.find.clear();
        self.help.open = true;
        self.help.quick = false;
        self.help.focus = true;
        self.help.top = true;
    }

    pub(crate) fn close_help(&mut self) {
        self.help.open = false;
        if !self.model.in_settings() {
            self.focus = Some(Focus::All);
        }
    }

    /// F1, and Esc in Help. Not while a question or a dialog is open, or a
    /// new shortcut is asked for.
    pub(crate) fn help_keys(&mut self, ctx: &egui::Context) {
        if self.shortcut_capture.is_some() {
            return;
        }
        let key = |key| ctx.input_mut(|i| i.consume_key(Modifiers::NONE, key));
        if self.help.open {
            if key(Key::F1) {
                self.close_help();
            } else if key(Key::Escape) {
                if self.help.find.is_empty() {
                    self.close_help();
                } else {
                    self.help.find.clear();
                    self.help.focus = true;
                }
            }
        } else if (self.model.in_settings() || self.box_has_keys()) && key(Key::F1) {
            let page = self.model.in_settings().then_some(self.settings_page);
            self.open_help(page);
        }
    }

    fn read_help(&mut self) {
        let text = |s: Option<ui_tray::shortcut::Shortcut>| s.map(|s| s.to_string());
        let keys = help::Keys {
            // On Linux the desktop sets it and does not tell which it is.
            shortcut: if cfg!(windows) {
                let current = self.hotkey.as_ref().map(crate::shell::Hotkey::current);
                text(current.flatten())
            } else {
                Some("Ctrl+Alt+S, or the one set in your desktop's settings".into())
            },
            preview: text(self.preview_shortcut.0),
            history: text(self.searches.shortcut.0),
        };
        if self.help.topics.is_empty() || self.help.keys != keys {
            self.help.topics = help::topics(&keys);
            self.help.keys = keys;
        }
    }

    /// The quick reference, below the search box.
    pub(crate) fn quick_reference(&mut self, ui: &mut egui::Ui) {
        if !self.help.quick {
            return;
        }
        if self.help.quick_items.is_empty() {
            self.help.quick_items = help::quick();
        }
        // Results stay in view below it.
        let room = (ui.ctx().content_rect().height() * 0.5).max(80.0);
        match help_view::quick(ui, &self.help.quick_items, room) {
            Some(Chosen::Search(search)) => self.try_search(&search),
            Some(Chosen::Help) => self.open_help(None),
            None => {}
        }
    }

    /// An example goes into the search box and runs.
    fn try_search(&mut self, search: &str) {
        self.help.open = false;
        self.model.show_settings(false);
        self.searches.search_box.reset();
        self.put_search(search);
        self.focus = Some(Focus::End);
    }

    pub(crate) fn help_page(&mut self, ui: &mut egui::Ui) {
        self.read_help();
        egui::Panel::left("help-topics")
            .resizable(false)
            .exact_size(210.0)
            .show_inside(ui, |ui| self.help_topics(ui));
        let help = &mut self.help;
        let Some(topic) = help.topics.get(help.topic) else {
            return;
        };
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("help", help.topic))
            .auto_shrink([false, false]);
        if std::mem::take(&mut help.top) {
            area = area.vertical_scroll_offset(0.0);
        }
        let mut search = None;
        egui::CentralPanel::default().show_inside(ui, |ui| {
            area.show(ui, |ui| {
                search = draw_topic(ui, topic, help.topic);
            });
        });
        if let Some(search) = search {
            self.try_search(&search);
        }
    }

    fn help_topics(&mut self, ui: &mut egui::Ui) {
        let help = &mut self.help;
        let find = ui.add(
            egui::TextEdit::singleline(&mut help.find)
                .hint_text("Find in help")
                .desired_width(f32::INFINITY),
        );
        if std::mem::take(&mut help.focus) {
            find.request_focus();
        }
        let held: Vec<bool> = help.topics.iter().map(|t| t.holds(&help.find)).collect();
        if find.changed()
            && !held.get(help.topic).copied().unwrap_or(false)
            && let Some(first) = held.iter().position(|h| *h)
        {
            help.topic = first;
            help.top = true;
        }
        if !held.contains(&true) {
            ui.label("Nothing found");
        }
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .id_salt("help-topics")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
                    let mut group = "";
                    for (n, topic) in help.topics.iter().enumerate().filter(|(n, _)| held[*n]) {
                        if topic.group != group {
                            if !group.is_empty() {
                                ui.add_space(8.0);
                            }
                            ui.weak(&topic.group);
                            group = &topic.group;
                        }
                        if ui.selectable_label(n == help.topic, &topic.title).clicked() {
                            help.topic = n;
                            help.top = true;
                        }
                    }
                });
            });
    }
}

/// The topic from top to bottom; `n`: its place among them. The example
/// that was clicked is returned.
fn draw_topic(ui: &mut egui::Ui, topic: &Topic, n: usize) -> Option<String> {
    ui.set_max_width(ui.available_width().min(760.0));
    ui.heading(&topic.title);
    ui.add_space(8.0);
    let mut search = None;
    let mut after_example = false;
    for (at, item) in topic.items.iter().enumerate() {
        let is_example = matches!(item, Item::Example { .. });
        if after_example && !is_example {
            ui.add_space(8.0);
        }
        after_example = is_example;
        match item {
            Item::Text(block) => preview_text::block(ui, block, (n, at)),
            Item::Example { searches, finds } => {
                search = help_view::example(ui, searches, finds).or(search);
            }
        }
    }
    search
}

/// The search box keeps the keyboard when "?" was clicked.
pub(crate) fn keep_typing(ctx: &egui::Context) {
    ctx.memory_mut(|m| m.request_focus(search_box::id()));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_of_settings_is_in_help_in_its_order() {
        let topics = help::topics(&help::Keys::default());
        let settings = topics.iter().filter(|t| t.group == "Settings");
        let titles: Vec<&str> = settings.map(|t| t.title.as_str()).collect();
        assert_eq!(titles, crate::settings_page::page_names());
    }

    #[test]
    fn every_topic_is_drawn_inside_its_width_without_overlaps() {
        let topics = help::topics(&help::Keys::default());
        let ctx = egui::Context::default();
        for width in [330.0, 900.0] {
            for (n, topic) in topics.iter().enumerate() {
                let input = || egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width, 4000.0),
                    )),
                    ..egui::RawInput::default()
                };
                let draw = || ctx.run_ui(input(), |ui| assert!(draw_topic(ui, topic, n).is_none()));
                draw();
                let out = draw();
                // Bold text is drawn over itself.
                let mut seen: Vec<(String, egui::Rect)> = Vec::new();
                for s in &out.shapes {
                    let egui::Shape::Text(t) = &s.shape else {
                        continue;
                    };
                    let text = t.galley.text().to_owned();
                    let rect = egui::Rect::from_min_size(t.pos, t.galley.size());
                    assert!(rect.right() <= width + 1.0, "{}: {text}", topic.title);
                    for (other, at) in &seen {
                        let both = rect.shrink(1.5).intersect(at.shrink(1.5));
                        let over = both.is_positive() && *other != text;
                        assert!(!over, "{}: {text} over {other}", topic.title);
                    }
                    seen.push((text, rect));
                }
                assert!(seen.len() > topic.items.len(), "{}", topic.title);
            }
        }
    }
}
