//! The search window's icons, drawn in code in the theme's colors.

use std::f32::consts::{PI, TAU};

use eframe::egui::{
    self, Color32, CornerRadius, Mesh, Painter, Pos2, Rect, Response, Sense, Shape, Stroke,
    StrokeKind, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    History,
    Saved,
    Preview,
    Settings,
    Help,
    /// Filled for a search that is saved.
    Star {
        filled: bool,
    },
    Remove,
}

/// The side of an icon's drawing, in points, and of its button.
pub const SIZE: f32 = 16.0;
pub const BUTTON: f32 = 26.0;

/// An icon to click. `name` shows when it is pointed at and is read to
/// screen readers; `on`: what it stands for is open.
pub fn button(ui: &mut egui::Ui, icon: Icon, name: &str, on: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(BUTTON), Sense::click());
    let look = ui.style().interact_selectable(&response, on);
    if on || response.hovered() || response.has_focus() {
        ui.painter()
            .rect_filled(rect, look.corner_radius, look.weak_bg_fill);
    }
    draw(ui.painter(), rect.center(), icon, look.fg_stroke.color);
    named(response, name, on)
}

/// A small icon inside something else, at `center`, dim until pointed at.
/// `on`: what it stands for is open or done.
pub fn small(
    ui: &egui::Ui,
    id: egui::Id,
    center: Pos2,
    icon: Icon,
    name: &str,
    on: bool,
) -> Response {
    let rect = Rect::from_center_size(center, Vec2::splat(SIZE + 4.0));
    let response = ui.interact(rect, id, Sense::click());
    let color = if response.hovered() || response.has_focus() {
        ui.visuals().strong_text_color()
    } else if on {
        ui.visuals().hyperlink_color
    } else {
        ui.visuals().weak_text_color()
    };
    draw(ui.painter(), center, icon, color);
    named(response, name, on)
}

fn named(response: Response, name: &str, on: bool) -> Response {
    response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, on, name));
    response.on_hover_text(name)
}

/// Draws `icon` around `c`.
pub fn draw(painter: &Painter, c: Pos2, icon: Icon, color: Color32) {
    let stroke = Stroke::new(1.5_f32, color);
    let at = |x: f32, y: f32| pos2(c.x + x, c.y + y);
    let line = |points: Vec<Pos2>| painter.add(Shape::line(points, stroke));
    match icon {
        Icon::History => {
            // A clock whose rim starts with an arrow turning back.
            let arc = (0..=24).map(|i| {
                let a = -PI + 0.35 + (TAU - 0.9) * i as f32 / 24.0;
                at(6.5 * a.cos(), 6.5 * a.sin())
            });
            line(arc.collect());
            line(vec![at(-7.5, -6.0), at(-6.2, -2.0), at(-2.2, -3.2)]);
            line(vec![at(0.0, -3.5), at(0.0, 0.5), at(3.0, 2.0)]);
        }
        Icon::Saved => {
            painter.add(Shape::closed_line(
                vec![
                    at(-4.5, -7.0),
                    at(4.5, -7.0),
                    at(4.5, 6.5),
                    at(0.0, 2.5),
                    at(-4.5, 6.5),
                ],
                stroke,
            ));
        }
        Icon::Preview => {
            let frame = Rect::from_center_size(c, vec2(15.0, 12.0));
            painter.rect_stroke(frame, CornerRadius::same(2), stroke, StrokeKind::Middle);
            line(vec![at(2.0, -6.0), at(2.0, 6.0)]);
        }
        Icon::Settings => {
            // A gear: eight teeth around a hole.
            let rim = (0..32).map(|i| {
                let a = TAU * (i as f32 - 0.5) / 32.0;
                let r = if i % 4 < 2 { 7.5 } else { 5.2 };
                at(r * a.cos(), r * a.sin())
            });
            painter.add(Shape::closed_line(rim.collect(), stroke));
            painter.circle_stroke(c, 2.2, stroke);
        }
        Icon::Help => {
            painter.circle_stroke(c, 7.2, stroke);
            let font = egui::FontId::proportional(12.0);
            painter.text(c, egui::Align2::CENTER_CENTER, "?", font, color);
        }
        Icon::Star { filled } => {
            let points: Vec<Pos2> = (0..10)
                .map(|i| {
                    let a = -PI / 2.0 + TAU * i as f32 / 10.0;
                    let r = if i % 2 == 0 { 7.0 } else { 3.1 };
                    at(r * a.cos(), r * a.sin() + 0.5)
                })
                .collect();
            if filled {
                // Not convex: triangles around its middle.
                let mut mesh = Mesh::default();
                mesh.colored_vertex(at(0.0, 0.5), color);
                for p in &points {
                    mesh.colored_vertex(*p, color);
                }
                for i in 0..10 {
                    mesh.add_triangle(0, 1 + i, 1 + (i + 1) % 10);
                }
                painter.add(Shape::mesh(mesh));
            }
            painter.add(Shape::closed_line(points, Stroke::new(1.2_f32, color)));
        }
        Icon::Remove => {
            line(vec![at(-3.5, -3.5), at(3.5, 3.5)]);
            line(vec![at(-3.5, 3.5), at(3.5, -3.5)]);
        }
    }
}
