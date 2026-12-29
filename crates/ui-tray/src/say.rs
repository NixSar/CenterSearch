//! How the window says things: an explanation in brackets and dimmed, a
//! warning (something to know or to do, nothing failed) and an error
//! (something failed or was refused) each in the theme's color with a sign
//! of its own, and a status on a filled background.

use eframe::egui::{self, RichText};

use crate::appearance::State;

const STATUS_SIZE: f32 = 13.0;
const WARNING: char = '\u{26A0}';
const ERROR: char = '\u{26D4}';
const CLOSE: &str = "\u{D7}";

/// The text style of descriptions, where a page has one of its own.
pub fn description_style() -> egui::TextStyle {
    egui::TextStyle::Name("description".into())
}

fn described(ui: &egui::Ui, text: &str) -> RichText {
    let text = RichText::new(in_brackets(text));
    let own = description_style();
    if ui.style().text_styles.contains_key(&own) {
        text.text_style(own)
    } else {
        text
    }
}

/// The space between an option and its description.
const UNDER: f32 = 3.0;

/// Brings what comes next to [`UNDER`] below what is there.
fn close_up(ui: &mut egui::Ui) {
    ui.add_space(UNDER - ui.spacing().item_spacing.y);
}

/// What a setting does.
pub fn explanation(ui: &mut egui::Ui, text: &str) -> egui::Response {
    close_up(ui);
    let text = described(ui, text).weak();
    ui.add(egui::Label::new(text).wrap())
}

fn in_brackets(text: &str) -> String {
    format!("({text})")
}

/// Where the text of a tick starts, from its left edge.
pub fn tick_indent(ui: &egui::Ui) -> f32 {
    ui.spacing().icon_width + ui.spacing().icon_spacing
}

/// Draws `body` this far from the left edge.
pub fn indented<T>(ui: &mut egui::Ui, by: f32, body: impl FnOnce(&mut egui::Ui) -> T) -> T {
    let mut rect = ui.available_rect_before_wrap();
    rect.min.x += by;
    ui.scope_builder(egui::UiBuilder::new().max_rect(rect), body)
        .inner
}

/// What an option does, under its tick: below the option's text.
pub fn tick_explanation(ui: &mut egui::Ui, text: &str) -> egui::Response {
    close_up(ui);
    let indent = tick_indent(ui);
    let text = described(ui, text).weak();
    indented(ui, indent, |ui| ui.add(egui::Label::new(text).wrap()))
}

/// A description that starts with "WARNING!": files or data can be lost.
pub fn danger(ui: &mut egui::Ui, text: &str) -> egui::Response {
    let text = described(ui, text).color(ui.visuals().warn_fg_color);
    ui.add(egui::Label::new(text).wrap())
}

/// How something is: small text on a filled background, beside its name. In
/// a wrapped row it goes to the next line where it does not fit.
pub fn status(ui: &mut egui::Ui, state: State, text: &str) -> egui::Response {
    const PAD: egui::Vec2 = egui::vec2(10.0, 2.0);
    let (fill, color) = state.colors();
    let font = egui::FontId::proportional(STATUS_SIZE);
    let width = ui.max_rect().width() - PAD.x * 2.0;
    let galley = ui
        .painter()
        .layout(text.to_owned(), font, color, width.max(40.0));
    let (rect, r) = ui.allocate_exact_size(galley.size() + PAD * 2.0, egui::Sense::hover());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, text));
    if ui.is_rect_visible(rect) {
        ui.painter().rect_filled(rect, 4.0, fill);
        ui.painter().galley(rect.min + PAD, galley, color);
    }
    r
}

/// Something to know or to do; nothing failed.
pub fn warning(ui: &mut egui::Ui, text: &str) -> egui::Response {
    signed(ui, WARNING, text, ui.visuals().warn_fg_color)
}

/// Something failed or was refused.
pub fn error(ui: &mut egui::Ui, text: &str) -> egui::Response {
    signed(ui, ERROR, text, ui.visuals().error_fg_color)
}

/// A message, if there is one, with a button that closes it; whether that
/// was clicked. `how`: [`warning`] or [`error`].
pub fn until_closed(
    ui: &mut egui::Ui,
    how: fn(&mut egui::Ui, &str) -> egui::Response,
    text: Option<&str>,
) -> bool {
    let Some(text) = text else {
        return false;
    };
    ui.horizontal_top(|ui| {
        let close = ui.small_button(CLOSE).on_hover_text("Close");
        close.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close this message")
        });
        how(ui, text);
        close.clicked()
    })
    .inner
}

fn signed(ui: &mut egui::Ui, sign: char, text: &str, color: egui::Color32) -> egui::Response {
    let text = RichText::new(format!("{sign} {text}")).color(color);
    ui.add(egui::Label::new(text).wrap())
}

/// A label from a plugin and the explanation it ends with in brackets.
pub fn label_and_explanation(label: &str) -> (&str, Option<&str>) {
    match label.strip_suffix(')').and_then(|l| l.split_once(" (")) {
        Some((name, explanation)) => (name, Some(explanation)),
        None => (label, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signs_are_in_the_window_s_fonts() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let font = egui::TextStyle::Body.resolve(ui.style());
            for sign in [WARNING, ERROR] {
                assert!(ui.fonts_mut(|f| f.has_glyph(&font, sign)), "{sign:?}");
            }
        });
    }

    #[test]
    fn a_message_goes_with_a_click_on_its_button() {
        let ctx = egui::Context::default();
        let mut message = Some("No.".to_owned());
        let mut frame = |events: Vec<egui::Event>| {
            let mut button = egui::Rect::NOTHING;
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                let from = ui.cursor().min;
                button = egui::Rect::from_min_size(from, egui::vec2(8.0, 8.0));
                if until_closed(ui, error, message.as_deref()) {
                    message = None;
                }
            });
            (button.center(), message.is_some())
        };
        let (at, _) = frame(Vec::new());
        let click = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        assert!(frame(vec![egui::Event::PointerMoved(at)]).1);
        assert!(frame(vec![click(true)]).1);
        assert!(!frame(vec![click(false)]).1);
    }

    #[test]
    fn a_long_status_stays_inside_the_page_and_a_short_one_beside_the_name() {
        let ctx = egui::Context::default();
        let long = "Disabled: It stopped 3 times within 10 minutes. ".repeat(6);
        let (mut name, mut short, mut wide, mut page) = (
            egui::Rect::NOTHING,
            egui::Rect::NOTHING,
            egui::Rect::NOTHING,
            egui::Rect::NOTHING,
        );
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(500.0, 600.0),
            )),
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            page = ui.max_rect();
            ui.horizontal_wrapped(|ui| {
                name = ui.label("OCR 1.1.0").rect;
                short = status(ui, State::Fine, "Up to date").rect;
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("OCR 1.1.0");
                wide = status(ui, State::Error, &long).rect;
            });
        });
        assert!(short.left() > name.right() && short.y_range().contains(name.center().y));
        assert!(wide.right() <= page.right() + 0.5, "{wide:?} in {page:?}");
        assert!(wide.height() > short.height() * 2.0);
    }

    #[test]
    fn a_description_is_3_below_its_option() {
        let ctx = egui::Context::default();
        let (mut under_label, mut under_tick) = (0.0, 0.0);
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            let option = ui.label("Option").rect;
            under_label = explanation(ui, "What it does.").rect.top() - option.bottom();
            let option = ui.checkbox(&mut true, "Option").rect;
            let under = tick_explanation(ui, "What it does.").rect;
            under_tick = under.top() - option.bottom();
            assert!(under.left() > option.left() + ui.spacing().icon_width);
        });
        assert!((under_label - 3.0).abs() < 0.5, "{under_label}");
        assert!((under_tick - 3.0).abs() < 0.5, "{under_tick}");
    }

    #[test]
    fn each_kind_has_its_own_look() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let v = ui.visuals();
            let looks = [v.warn_fg_color, v.error_fg_color, v.weak_text_color()];
            assert_ne!(looks[0], looks[1]);
            assert_ne!(looks[1], looks[2]);
            assert_ne!(looks[0], looks[2]);
        });
        assert_ne!(WARNING, ERROR);
        assert_eq!(in_brackets("Much slower."), "(Much slower.)");
    }

    #[test]
    fn a_plugin_s_label_can_end_with_its_explanation() {
        assert_eq!(
            label_and_explanation("Latin (English, French)"),
            ("Latin", Some("English, French"))
        );
        assert_eq!(label_and_explanation("Greek"), ("Greek", None));
    }
}
