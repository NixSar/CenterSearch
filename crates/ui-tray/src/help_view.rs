//! The examples of the help, to click, and the quick reference under the
//! search box.

use eframe::egui::{self, CursorIcon, Label, RichText, Sense, TextWrapMode, vec2};

use crate::help::Item;

/// The room for an example's searches; what they find stands beside it.
const SEARCHES: f32 = 270.0;
/// The quick reference has two columns from this width on.
const TWO_COLUMNS: f32 = 1000.0;

/// What was chosen in the quick reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen {
    /// This search goes into the search box.
    Search(String),
    /// "All help".
    Help,
}

/// One example. The search that was clicked is returned.
pub fn example(ui: &mut egui::Ui, searches: &[String], finds: &str) -> Option<String> {
    let mut clicked = None;
    let width = ui.available_width();
    let left = SEARCHES.min(width * 0.45);
    // Several short ones go beside each other, a long one onto more lines.
    let (layout, wrap) = if searches.len() > 1 {
        let row = egui::Layout::left_to_right(egui::Align::Min);
        (row.with_main_wrap(true), TextWrapMode::Extend)
    } else {
        (egui::Layout::top_down(egui::Align::Min), TextWrapMode::Wrap)
    };
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(vec2(left, 0.0), layout, |ui| {
            ui.set_min_width(left);
            for search in searches {
                let text = RichText::new(search)
                    .monospace()
                    .color(ui.visuals().hyperlink_color)
                    .background_color(ui.visuals().extreme_bg_color);
                let shown = ui
                    .add(
                        Label::new(text)
                            .wrap_mode(wrap)
                            .selectable(false)
                            .sense(Sense::click()),
                    )
                    .on_hover_cursor(CursorIcon::PointingHand)
                    .on_hover_text("Search for this");
                if shown.clicked() {
                    clicked = Some(search.clone());
                }
            }
        });
        ui.add(Label::new(finds).wrap());
    });
    clicked
}

/// The quick reference, `room` high at most.
pub fn quick(ui: &mut egui::Ui, items: &[Item], room: f32) -> Option<Chosen> {
    let mut chosen = None;
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.strong("How to search");
            let right = egui::Layout::right_to_left(egui::Align::Center);
            ui.with_layout(right, |ui| {
                // The links' color, which can be read on the background, so
                // the background's can be read on it.
                let v = ui.visuals();
                let (fill, on_it) = (v.hyperlink_color, v.extreme_bg_color);
                let text = RichText::new("All help").color(on_it).strong();
                if ui.add(egui::Button::new(text).fill(fill)).clicked() {
                    chosen = Some(Chosen::Help);
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt("quick-reference")
            .max_height(room)
            .show(ui, |ui| {
                let columns = if ui.available_width() < TWO_COLUMNS {
                    1
                } else {
                    2
                };
                let each = items.len().div_ceil(columns).max(1);
                ui.columns(columns, |sides| {
                    for (ui, items) in sides.iter_mut().zip(items.chunks(each)) {
                        for item in items {
                            if let Item::Example { searches, finds } = item
                                && let Some(search) = example(ui, searches, finds)
                            {
                                chosen = Some(Chosen::Search(search));
                            }
                        }
                    }
                });
            });
    });
    chosen
}

#[cfg(test)]
mod tests {
    use eframe::egui::{Event, Modifiers, PointerButton, Pos2, Rect};

    use super::*;

    /// Draws the quick reference in memory and gives where each text is.
    fn frame(
        ctx: &egui::Context,
        width: f32,
        events: Vec<Event>,
    ) -> (Option<Chosen>, Vec<(String, Rect)>) {
        let mut chosen = None;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width, 700.0))),
            events,
            ..egui::RawInput::default()
        };
        let out = ctx.run_ui(input, |ui| {
            chosen = quick(ui, &crate::help::quick(), 500.0);
        });
        let texts = out.shapes.iter().filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some((
                t.galley.text().to_owned(),
                Rect::from_min_size(t.pos, t.galley.size()),
            )),
            _ => None,
        });
        (chosen, texts.collect())
    }

    fn click(ctx: &egui::Context, width: f32, text: &str) -> Option<Chosen> {
        frame(ctx, width, Vec::new());
        let (_, texts) = frame(ctx, width, Vec::new());
        let at = texts.iter().find(|(t, _)| t == text);
        let at = at.unwrap_or_else(|| panic!("{text} is not drawn: {texts:?}"));
        let pos = at.1.center();
        let button = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        frame(ctx, width, vec![Event::PointerMoved(pos)]);
        frame(ctx, width, vec![button(true)]);
        frame(ctx, width, vec![button(false)]).0
    }

    #[test]
    fn a_click_on_an_example_gives_its_search() {
        for width in [500.0, 1300.0] {
            let ctx = egui::Context::default();
            for search in ["jpg|png", "video:", "case:README"] {
                let chosen = click(&ctx, width, search);
                assert_eq!(chosen, Some(Chosen::Search(search.into())), "{width}");
            }
            assert_eq!(click(&ctx, width, "either word"), None);
            assert_eq!(click(&ctx, width, "All help"), Some(Chosen::Help));
        }
    }

    #[test]
    fn nothing_overlaps_or_leaves_the_window() {
        for width in [420.0, 700.0, 1300.0] {
            let ctx = egui::Context::default();
            frame(&ctx, width, Vec::new());
            let (_, texts) = frame(&ctx, width, Vec::new());
            for (i, (text, rect)) in texts.iter().enumerate() {
                assert!(
                    rect.right() <= width && rect.left() >= 0.0,
                    "{text} {rect:?}"
                );
                for (other, at) in &texts[..i] {
                    let both = rect.shrink(1.0).intersect(at.shrink(1.0));
                    assert!(!both.is_positive(), "{text} over {other} at {width}");
                }
            }
        }
    }
}
