//! What a password box holds. The text box itself gets only dots, so its
//! undo history, its layout and the clipboard never hold the password.

use std::any::TypeId;
use std::collections::VecDeque;
use std::ops::Range;

use core_protocol::images::MAX_PASSWORD;
use eframe::egui::{self, TextBuffer};
use zeroize::{Zeroize, Zeroizing};

const DOT: char = '\u{2022}';
/// What egui gets in place of a text that was typed or pasted.
const TAKEN: char = '\u{F8F0}';

/// A password being typed. It never grows out of its memory, which is
/// overwritten with zeros by [`wipe`](Self::wipe) and when it is dropped.
pub struct SecretText {
    text: Zeroizing<String>,
    dots: String,
    /// Typed or pasted in this frame, on its way into the box.
    typed: VecDeque<Zeroizing<String>>,
    /// The box, once it was shown.
    id: Option<egui::Id>,
}

impl Default for SecretText {
    fn default() -> Self {
        Self {
            text: Zeroizing::new(String::with_capacity(MAX_PASSWORD)),
            dots: String::new(),
            typed: VecDeque::new(),
            id: None,
        }
    }
}

impl SecretText {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Overwrites it with zeros; it is empty then.
    pub fn wipe(&mut self) {
        self.text.zeroize();
        self.dots.clear();
    }

    fn at(&self, chars: usize) -> usize {
        self.text
            .char_indices()
            .nth(chars)
            .map_or(self.text.len(), |(i, _)| i)
    }

    fn changed(&mut self) {
        self.dots = self.text.chars().map(|_| DOT).collect();
    }

    /// The box, `width` wide.
    pub fn show(&mut self, ui: &mut egui::Ui, width: f32) -> egui::Response {
        self.take_typed(ui);
        // A fixed size: in a grid a text box otherwise gets the narrowest
        // column.
        // As high as any text box: its text and 2 above and below.
        let text = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        let r = ui.add_sized(
            [width, text],
            egui::TextEdit::singleline(self)
                .password(true)
                .hint_text("Type the password"),
        );
        self.typed.clear();
        self.id = Some(r.id);
        r
    }

    /// Takes what was typed or pasted out of egui's input while the box has
    /// the keys: egui copies its input before a text box reads it.
    fn take_typed(&mut self, ui: &egui::Ui) {
        if self.id.is_none() || ui.memory(|m| m.focused()) != self.id {
            return;
        }
        ui.input_mut(|i| {
            for t in i.events.iter_mut().filter_map(text_of) {
                if !matches!(t.as_str(), "" | "\n" | "\r") && !t.chars().eq([TAKEN]) {
                    self.typed
                        .push_back(Zeroizing::new(std::mem::replace(t, TAKEN.into())));
                }
            }
            for t in i.raw.events.iter_mut().filter_map(text_of) {
                t.zeroize();
            }
        });
    }

    fn insert(&mut self, text: &str, char_index: usize) -> usize {
        let mut at = self.at(char_index);
        let mut taken = 0;
        for c in text.chars() {
            let c = if matches!(c, '\r' | '\n') { ' ' } else { c };
            if self.text.len() + c.len_utf8() > MAX_PASSWORD {
                break;
            }
            self.text.insert(at, c);
            at += c.len_utf8();
            taken += 1;
        }
        self.changed();
        taken
    }
}

/// The text an event brings, if it brings one.
fn text_of(event: &mut egui::Event) -> Option<&mut String> {
    use egui::{Event, ImeEvent};
    match event {
        Event::Text(t)
        | Event::Paste(t)
        | Event::Ime(ImeEvent::Commit(t) | ImeEvent::Preedit(t)) => Some(t),
        _ => None,
    }
}

impl TextBuffer for SecretText {
    fn is_mutable(&self) -> bool {
        true
    }

    fn as_str(&self) -> &str {
        &self.dots
    }

    fn insert_text(&mut self, text: &str, char_index: usize) -> usize {
        if text.chars().eq([TAKEN])
            && let Some(typed) = self.typed.pop_front()
        {
            return self.insert(&typed, char_index);
        }
        self.insert(text, char_index)
    }

    fn delete_char_range(&mut self, chars: Range<usize>) {
        let bytes = self.at(chars.start)..self.at(chars.end);
        self.text.drain(bytes);
        self.changed();
    }

    /// Undo and redo hand back dots: they change nothing.
    fn replace_with(&mut self, _text: &str) {}

    fn clear(&mut self) {
        self.wipe();
    }

    fn take(&mut self) -> String {
        self.wipe();
        String::new()
    }

    fn type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(ctx: &egui::Context, secret: &mut SecretText, events: Vec<egui::Event>) {
        let input = egui::RawInput {
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            // egui copies the events before its text boxes read them.
            secret.take_typed(ui);
            ui.input(|i| {
                for e in &i.events {
                    if let egui::Event::Text(t) | egui::Event::Paste(t) = e {
                        assert!(t.chars().all(|c| c == TAKEN), "egui gets it");
                    }
                }
            });
            secret.show(ui, 180.0).request_focus();
            ui.input(|i| {
                for e in &i.raw.events {
                    if let egui::Event::Text(t) | egui::Event::Paste(t) = e {
                        assert!(t.is_empty(), "still in the input");
                    }
                }
            });
        });
    }

    fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::Event {
        egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn a_password_is_typed_changed_and_wiped() {
        let mut s = SecretText::default();
        let place = s.text.as_ptr();
        assert_eq!(s.insert_text("letters", 0), 7);
        assert_eq!(s.insert_text("ž", 2), 1);
        assert_eq!((s.text(), s.as_str().chars().count()), ("ležtters", 8));
        s.delete_char_range(2..4);
        assert_eq!(s.text(), "leters");
        assert!(!s.as_str().contains('l'));
        assert_eq!(
            s.insert_text(&"x".repeat(MAX_PASSWORD), 6),
            MAX_PASSWORD - 6
        );
        assert_eq!(s.text.as_ptr(), place, "it stays in its memory");
        s.wipe();
        assert!(s.is_empty() && s.as_str().is_empty());
        assert_eq!(s.text.capacity(), MAX_PASSWORD);
    }

    #[test]
    fn the_box_takes_what_is_typed_and_its_undo_brings_nothing_back() {
        let ctx = egui::Context::default();
        let mut s = SecretText::default();
        typed(&ctx, &mut s, Vec::new());
        typed(&ctx, &mut s, vec![egui::Event::Text("tajna".into())]);
        typed(&ctx, &mut s, vec![egui::Event::Paste("123".into())]);
        assert_eq!(s.text(), "tajna123");
        typed(
            &ctx,
            &mut s,
            vec![key(egui::Key::Backspace, egui::Modifiers::NONE)],
        );
        assert_eq!(s.text(), "tajna12");
        s.wipe();
        for _ in 0..4 {
            typed(
                &ctx,
                &mut s,
                vec![key(egui::Key::Z, egui::Modifiers::COMMAND)],
            );
            assert!(s.is_empty());
        }
    }
}
