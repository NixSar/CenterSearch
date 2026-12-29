//! The saved searches on screen, under their icon.

use eframe::egui;

use crate::saved::Saved;
use crate::say;

/// The list is no wider and no higher than this.
const MAX: egui::Vec2 = egui::vec2(460.0, 400.0);

/// The list, one line for each search; the place of the one that was
/// clicked. A line too long for it ends in "…" and is shown whole when
/// pointed at.
pub fn list(ui: &mut egui::Ui, saved: &Saved) -> Option<usize> {
    if saved.searches.is_empty() {
        ui.label("No saved searches yet.");
        say::explanation(ui, "Click the star beside the search box to add one.");
        return None;
    }
    let lines: Vec<String> = saved
        .searches
        .iter()
        .map(|s| match &s.shortcut {
            Some(n) => format!("{n}:   {}", s.text),
            None => s.text.clone(),
        })
        .collect();
    let font = egui::TextStyle::Button.resolve(ui.style());
    let padding = 2.0 * ui.spacing().button_padding.x;
    let widths: Vec<f32> = lines
        .iter()
        .map(|l| {
            let color = egui::Color32::PLACEHOLDER;
            let galley = ui.fonts_mut(|f| f.layout_no_wrap(l.clone(), font.clone(), color));
            galley.size().x.ceil() + padding
        })
        .collect();
    // The popup remembers the size it had with other searches: the list
    // takes the size of these.
    let window = ui.ctx().content_rect();
    let most = MAX.min(egui::vec2(
        window.width() - 24.0,
        window.bottom() - ui.cursor().top() - 12.0,
    ));
    ui.set_width(widths.iter().copied().fold(0.0, f32::max).min(most.x));
    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
    let mut chosen = None;
    egui::ScrollArea::vertical()
        .max_height(most.y)
        .min_scrolled_height(most.y)
        .show(ui, |ui| {
            for (i, line) in lines.iter().enumerate() {
                let mut button = ui.button(line);
                if widths[i] > ui.available_width() {
                    button = button.on_hover_text(line);
                }
                if button.clicked() {
                    chosen = Some(i);
                }
            }
        });
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, Rect, vec2};

    /// The list under its icon, a few frames after it was opened: each text,
    /// where it is and what is visible around it.
    fn opened(ctx: &egui::Context, saved: &Saved) -> Vec<(String, Rect, Rect)> {
        let mut shapes = Vec::new();
        for open in [false, false, true, true, true, true] {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 600.0))),
                ..egui::RawInput::default()
            };
            shapes = ctx
                .run_ui(input, |ui| {
                    let icon = ui.button("icon");
                    egui::Popup::menu(&icon)
                        .open(open)
                        .show(|ui| list(ui, saved));
                })
                .shapes;
        }
        let texts = shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((
                t.galley.text().to_owned(),
                t.visual_bounding_rect(),
                s.clip_rect,
            )),
            _ => None,
        });
        texts.collect()
    }

    #[test]
    fn every_saved_search_is_seen_whole_also_after_more_were_saved() {
        let ctx = egui::Context::default();
        let mut saved = Saved::default();
        for text in [
            "invoice",
            "receipt",
            "photo: in:\"Pictures\" | video: in:\"Videos\" size:>10mb date:this year",
            "doc: doctext:contract | doctext:agreement in:\"Documents\" date:last year !draft",
            "the last one",
        ] {
            saved.add(text, None).unwrap();
            let drawn = opened(&ctx, &saved);
            for s in &saved.searches {
                let (_, at, seen) = drawn
                    .iter()
                    .find(|(t, ..)| *t == s.text)
                    .unwrap_or_else(|| panic!("{} is not drawn", s.text));
                assert!(seen.contains_rect(*at), "{}: {at:?} in {seen:?}", s.text);
                assert!(at.height() < 20.0, "{} is one line: {at:?}", s.text);
            }
        }
    }

    #[test]
    fn a_search_too_long_for_the_list_does_not_widen_it() {
        let ctx = egui::Context::default();
        let mut saved = Saved::default();
        saved.add(&"invoice ".repeat(30), None).unwrap();
        let drawn = opened(&ctx, &saved);
        let (_, at, seen) = drawn.iter().find(|(t, ..)| t.contains("invoice")).unwrap();
        assert!(at.width() <= MAX.x && at.height() < 20.0, "{at:?}");
        assert!(seen.contains_rect(*at), "{at:?} in {seen:?}");
    }
}
