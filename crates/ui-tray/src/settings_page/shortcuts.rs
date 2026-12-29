//! Settings > General > Window: the shortcut that shows or hides the window from
//! any program, tried at once, and those of the preview and history panes. Chosen by
//! pressing them; saved with `window.toml`. Needs no service.

use eframe::egui;
use ui_tray::say;
use ui_tray::shortcut::{Choice, HistoryChoice, Pressed, PreviewChoice, Shortcut, pressed};

use super::GENERAL;
use crate::{Window, shell};

const ROW: &str = "Keyboard shortcut";
const PREVIEW_ROW: &str = "Preview shortcut";
const HISTORY_ROW: &str = "History shortcut";
const CHANGE: &str = "Change…";

/// The error about a shortcut Windows refuses.
fn used(shortcut: Shortcut) -> String {
    format!("{shortcut} is used by another program. Choose another.")
}

/// The name [`ui_tray::shortcut`] has for a key.
fn key_name(key: egui::Key) -> &'static str {
    use egui::Key;
    match key {
        Key::ArrowUp => "Up",
        Key::ArrowDown => "Down",
        Key::ArrowLeft => "Left",
        Key::ArrowRight => "Right",
        Key::PageUp => "Page Up",
        Key::PageDown => "Page Down",
        Key::Minus => "-",
        Key::Equals => "=",
        Key::OpenBracket => "[",
        Key::CloseBracket => "]",
        Key::Semicolon => ";",
        Key::Quote => "'",
        Key::Comma => ",",
        Key::Period => ".",
        Key::Slash => "/",
        Key::Backslash => "\\",
        Key::Backtick => "`",
        // Letters, digits, F1 and on, Space, Enter, Tab, Home, End,
        // Insert, Delete and Escape have the same name in both.
        other => other.name(),
    }
}

/// The name of a pressed key by what the keyboard in use has on it. Found
/// from its place: with Shift, or where Ctrl+Alt types a third character,
/// the key by its character is another one. Empty: no shortcut can have it.
#[cfg(windows)]
fn pressed_name(key: egui::Key, place: Option<egui::Key>) -> &'static str {
    let english = key_name(place.unwrap_or(key));
    if english == "Escape" {
        return english;
    }
    ui_tray::keyboard::name_here(english).unwrap_or_default()
}

/// The name of a pressed key: its letter, or the key at that place on an
/// English keyboard.
#[cfg(not(windows))]
fn pressed_name(key: egui::Key, place: Option<egui::Key>) -> &'static str {
    let name = key_name(key);
    if matches!(name.as_bytes(), [b'A'..=b'Z']) {
        return name;
    }
    key_name(place.unwrap_or(key))
}

/// The key pressed.
fn press(e: &egui::Event) -> Option<(&'static str, egui::Modifiers)> {
    match e {
        egui::Event::Key {
            key,
            physical_key,
            pressed: true,
            repeat: false,
            modifiers,
        } => Some((pressed_name(*key, *physical_key), *modifiers)),
        _ => None,
    }
}

/// Says so when the shortcut is also AltGr and a key that type a character.
fn also_types(ui: &mut egui::Ui, shortcut: Option<Shortcut>) {
    #[cfg(windows)]
    if let Some(s) = shortcut
        && let Some(typed) = ui_tray::keyboard::also_types(s)
    {
        let shift = if s.shift { "Shift+" } else { "" };
        let text = format!(
            "{s} is the same as AltGr+{shift}{}, which types {typed}. With this shortcut set, it no longer types it.",
            s.key
        );
        say::warning(ui, &text);
    }
    #[cfg(not(windows))]
    let _ = (ui, shortcut);
}

/// The shortcuts chosen on the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Keys {
    /// Shows or hides the window.
    Window,
    /// Turns the preview pane on and off.
    Preview,
    /// Opens and closes the history pane.
    History,
}

impl Window {
    /// The chosen shortcut that does not work: Windows refused it when the
    /// program started.
    pub(super) fn shortcut_refused(&self) -> Option<Shortcut> {
        let hotkey = self.hotkey.as_ref()?;
        self.shortcut.0.filter(|_| hotkey.current().is_none())
    }

    /// Whether a pane's shortcut was pressed. It is taken out, so the search
    /// box does not read it too.
    pub(crate) fn pressed(&self, ctx: &egui::Context, shortcut: Option<Shortcut>) -> bool {
        let Some(shortcut) = shortcut else {
            return false;
        };
        let is_it = |e: &egui::Event| {
            press(e).is_some_and(|(key, held)| {
                pressed(key, held.ctrl, held.alt, held.shift) == Pressed::Taken(shortcut)
            })
        };
        ctx.input_mut(|i| {
            let found = i.events.iter().any(is_it);
            if found {
                // With Ctrl and Alt some keys type a character as well.
                i.events
                    .retain(|e| !is_it(e) && !matches!(e, egui::Event::Text(_)));
            }
            found
        })
    }

    /// While "Change…" waits: takes the keys pressed, so nothing else on
    /// the page reads them, and makes the first one the shortcut.
    pub(super) fn capture_shortcut(&mut self, ctx: &egui::Context) {
        let Some(which) = self.shortcut_capture else {
            return;
        };
        // A window that is closing or behind another program asks for
        // nothing.
        let away = ctx.input(|i| {
            let v = i.viewport();
            v.close_requested() || v.focused == Some(false)
        });
        if away {
            self.shortcut_capture = None;
            self.shortcut_note = None;
            return;
        }
        let (press, clipboard) = ctx.input_mut(|i| {
            let (mut first, mut clipboard) = (None, false);
            i.events.retain(|e| {
                match e {
                    egui::Event::Key { .. } | egui::Event::Text(_) => first = first.or(press(e)),
                    // The copy, cut and paste keys arrive as these, without
                    // saying which keys they were.
                    egui::Event::Copy | egui::Event::Cut | egui::Event::Paste(_) => {
                        clipboard = true;
                    }
                    _ => return true,
                }
                false
            });
            (first, clipboard)
        });
        let note = |text: &str| Some((which, text.to_owned()));
        let Some((key, held)) = press else {
            if clipboard {
                self.shortcut_note =
                    note("The keys for copy, cut and paste cannot be used. Choose another.");
            }
            return;
        };
        match pressed(key, held.ctrl, held.alt, held.shift) {
            Pressed::Cancel => {
                self.shortcut_capture = None;
                self.shortcut_note = None;
            }
            Pressed::KeyNotOffered => {
                self.shortcut_note = note("This key cannot be used. Choose another.");
            }
            Pressed::NeedsCtrlOrAlt => {
                self.shortcut_note = note("Hold Ctrl or Alt and press the key with it.");
            }
            Pressed::Taken(shortcut) => {
                self.shortcut_capture = None;
                self.choose_shortcut(which, Some(shortcut));
            }
        }
    }

    /// Makes `new` the shortcut, unless another one is the same or, for
    /// the window's, Windows does not take it; then the one in use stays
    /// and the row says why.
    fn choose_shortcut(&mut self, which: Keys, new: Option<Shortcut>) {
        // On Linux the desktop has the window's shortcut.
        let window = self.shortcut.0.filter(|_| cfg!(windows));
        let all = [
            (Keys::Window, window, ROW),
            (Keys::Preview, self.preview_shortcut.0, PREVIEW_ROW),
            (Keys::History, self.searches.shortcut.0, HISTORY_ROW),
        ];
        let same = all.iter().find(|(k, s, _)| *k != which && *s == new);
        self.shortcut_note = None;
        if let (Some(new), Some((_, _, row))) = (new, same) {
            let text = format!("{new} is already set for \"{row}\". Choose another.");
            self.shortcut_note = Some((which, text));
            return;
        }
        match which {
            Keys::Preview => self.preview_shortcut = PreviewChoice(new),
            Keys::History => self.searches.shortcut = HistoryChoice(new),
            Keys::Window => {
                let Some(hotkey) = self.hotkey.as_mut() else {
                    return;
                };
                if hotkey.set(new) {
                    self.shortcut = Choice(new);
                } else {
                    self.shortcut_note = new.map(|s| (which, used(s)));
                }
            }
        }
    }

    /// A shortcut's row: its name, `current` in the window's words, and the
    /// buttons that change it.
    fn shortcut_row(
        &mut self,
        ui: &mut egui::Ui,
        which: Keys,
        name: &str,
        chosen: bool,
        current: Option<String>,
    ) {
        self.row(ui, GENERAL, name, |s, ui| {
            if s.shortcut_capture == Some(which) {
                ui.strong("Press the new shortcut, or Esc to cancel");
                if ui.button("Cancel").clicked() {
                    s.shortcut_capture = None;
                    s.shortcut_note = None;
                }
                return;
            }
            match current {
                Some(shortcut) => {
                    ui.strong(shortcut);
                }
                None if !chosen => {
                    ui.label("None");
                }
                // A chosen shortcut that Windows refused is named in the
                // error below the row.
                None => {}
            }
            if s.button(ui, GENERAL, CHANGE).clicked() {
                s.shortcut_capture = Some(which);
                s.shortcut_note = None;
            }
            if chosen && s.button(ui, GENERAL, "Clear").clicked() {
                s.choose_shortcut(which, None);
            }
        });
    }

    fn shortcut_noted(&self, which: Keys) -> Option<String> {
        let note = self.shortcut_note.as_ref();
        note.filter(|(at, _)| *at == which).map(|(_, n)| n.clone())
    }

    pub(super) fn shortcuts(&mut self, ui: &mut egui::Ui) {
        if !cfg!(windows) {
            self.row(ui, GENERAL, ROW, |_, ui| {
                ui.label("Set in your desktop's keyboard settings");
            });
            return;
        }
        let Some(current) = self.hotkey.as_ref().map(shell::Hotkey::current) else {
            self.name(ui, GENERAL, ROW);
            say::error(
                ui,
                "Windows did not let CenterSearch set a shortcut. Start CenterSearch again.",
            );
            return;
        };
        let chosen = self.shortcut.0.is_some();
        let text = current.map(|s| s.to_string());
        self.shortcut_row(ui, Keys::Window, ROW, chosen, text);
        let refused = || self.shortcut_refused().map(used);
        if let Some(note) = self.shortcut_noted(Keys::Window).or_else(refused) {
            say::error(ui, &note);
        }
        also_types(ui, current);
    }

    /// The preview pane's shortcut, which works in this window only.
    pub(super) fn preview_shortcut(&mut self, ui: &mut egui::Ui) {
        let text = self.preview_shortcut.0.map(|s| s.to_string());
        ui.push_id("preview-shortcut", |ui| {
            self.shortcut_row(ui, Keys::Preview, PREVIEW_ROW, text.is_some(), text);
        });
        if let Some(note) = self.shortcut_noted(Keys::Preview) {
            say::error(ui, &note);
        }
        also_types(ui, self.preview_shortcut.0);
    }

    /// The history pane's shortcut, which works in this window only.
    pub(super) fn history_shortcut(&mut self, ui: &mut egui::Ui) {
        let text = self.searches.shortcut.0.map(|s| s.to_string());
        ui.push_id("history-shortcut", |ui| {
            self.shortcut_row(ui, Keys::History, HISTORY_ROW, text.is_some(), text);
        });
        if let Some(note) = self.shortcut_noted(Keys::History) {
            say::error(ui, &note);
        }
        also_types(ui, self.searches.shortcut.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_on_offer_is_a_key_the_window_can_be_told_of() {
        let named: std::collections::HashSet<&str> =
            egui::Key::ALL.iter().map(|k| key_name(*k)).collect();
        for key in ui_tray::shortcut::KEYS {
            assert!(named.contains(key), "{key}");
        }
        assert_eq!(key_name(egui::Key::Escape), "Escape");
        assert_eq!(key_name(egui::Key::Num1), "1");
        assert_eq!(key_name(egui::Key::Equals), "=");
    }
}
