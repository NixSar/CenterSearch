//! What the local results and the paired computers' table share: the
//! headings and the drawing of a row.

use core_protocol::message::{MAX_PATH, MatchLine, ResultRow};
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Shape, Stroke, Vec2, pos2};
use ui_tray::{columns, format};

/// The size and colors of a table's rows.
pub(crate) struct Look {
    pub width: f32,
    /// One line of a row; a file found by its text has two, the matching
    /// line under the name.
    pub line: f32,
    /// The space under each row.
    pub space: f32,
    pub font: FontId,
    pub text: Color32,
    pub weak: Color32,
}

impl Look {
    pub(crate) fn of(ui: &egui::Ui) -> Self {
        let line = ui.text_style_height(&egui::TextStyle::Body) + 4.0;
        Self {
            width: ui.available_width(),
            line,
            space: ui.spacing().item_spacing.y,
            font: FontId::proportional(line - 6.0),
            text: ui.visuals().text_color(),
            weak: ui.visuals().weak_text_color(),
        }
    }

    /// From one row of one line to the next.
    pub(crate) fn step(&self) -> f32 {
        self.line + self.space
    }
}

/// What was done with the headings in this frame.
#[derive(Default)]
pub(crate) struct Used {
    /// The heading clicked.
    pub clicked: Option<usize>,
    /// The edge dragged and how far, a share of the width.
    pub dragged: Option<(usize, f32)>,
    /// An edge was let go.
    pub let_go: bool,
}

/// The column headings; the edges between them can be dragged. `sorted`:
/// the column the rows are sorted by, and whether from Z to A.
pub(crate) fn headings(
    ui: &mut egui::Ui,
    look: &Look,
    names: &[&str],
    edges: &[f32],
    sorted: Option<(usize, bool)>,
) -> Used {
    let mut used = Used::default();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(look.width, look.line), Sense::hover());
    let id = ui.id().with("headings");
    for (i, name) in names.iter().enumerate() {
        let cell = cell(rect, edges, i);
        let response = ui.interact(cell, id.with(i), Sense::click());
        let painter = ui.painter_at(cell);
        let text = painter.text(
            cell.left_center() + Vec2::new(4.0, 0.0),
            Align2::LEFT_CENTER,
            name,
            look.font.clone(),
            if response.hovered() {
                look.text
            } else {
                look.weak
            },
        );
        if let Some((_, descending)) = sorted.filter(|(column, _)| *column == i) {
            // A small triangle: up for A to Z, down for Z to A.
            let c = pos2(text.right() + 9.0, cell.center().y);
            let (tip, base) = if descending { (3.0, -3.0) } else { (-3.0, 3.0) };
            painter.add(Shape::convex_polygon(
                vec![
                    pos2(c.x, c.y + tip),
                    pos2(c.x - 4.0, c.y + base),
                    pos2(c.x + 4.0, c.y + base),
                ],
                look.weak,
                Stroke::NONE,
            ));
        }
        if response.clicked() {
            used.clicked = Some(i);
        }
    }
    // The handles sit over the edges, after the headings, so they win.
    for edge in 0..names.len() - 1 {
        let x = rect.left() + edges[edge + 1];
        let handle = Rect::from_center_size(pos2(x, rect.center().y), Vec2::new(8.0, look.line));
        let response = ui.interact(handle, id.with(("edge", edge)), Sense::drag());
        // Linux: setting this cursor stops the window drawing (KDE
        // Plasma on Wayland), so the arrow stays.
        if cfg!(windows) && (response.hovered() || response.dragged()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if response.dragged() && look.width > 0.0 {
            used.dragged = Some((edge, response.drag_delta().x / look.width));
        }
        used.let_go |= response.drag_stopped();
        ui.painter().vline(
            x,
            rect.y_range(),
            ui.visuals().widgets.noninteractive.bg_stroke,
        );
    }
    used
}

/// Column `i` of a row.
pub(crate) fn cell(row: Rect, edges: &[f32], i: usize) -> Rect {
    Rect::from_min_max(
        pos2(row.left() + edges[i], row.top()),
        pos2(row.left() + edges[i + 1], row.bottom()),
    )
}

/// The mouse scrolls no rows by dragging, a finger does.
pub(crate) fn scroll_area(ui: &egui::Ui) -> egui::ScrollArea {
    let area = egui::ScrollArea::vertical().auto_shrink([false, false]);
    if ui.input(|i| i.pointer.any_down() && !i.any_touches()) {
        area.scroll_source(egui::scroll_area::ScrollSource {
            drag: false,
            ..Default::default()
        })
    } else {
        area
    }
}

/// The fill behind a row that is selected or under the mouse.
pub(crate) fn fill(ui: &egui::Ui, rect: Rect, selected: bool, hovered: bool) {
    let color = if selected {
        ui.visuals().selection.bg_fill
    } else if hovered {
        ui.visuals().widgets.hovered.weak_bg_fill
    } else {
        return;
    };
    ui.painter().rect_filled(rect, 2.0, color);
}

/// A row's texts, in the order of [`columns::HEADINGS`].
pub(crate) fn cells(row: &ResultRow, zone: &localtime::Zone) -> [String; 6] {
    let date = |at: i64| format::date(at, zone.offset_at(at));
    let name_cut = row.cut && row.folder.len() + 4 <= MAX_PATH;
    // A cut row shows "..." where it was cut: the folder when it is at the
    // limit, otherwise the name.
    let folder_cut = row.cut && !name_cut;
    let cut = |text: &str, cut: bool| {
        if cut {
            format!("{text}...")
        } else {
            text.to_owned()
        }
    };
    [
        cut(&row.name, name_cut),
        // The ending of a cut name is not known.
        if name_cut && !row.is_dir {
            String::new()
        } else {
            columns::kind(&row.name, row.is_dir).to_owned()
        },
        cut(&row.folder, folder_cut),
        if row.is_dir {
            String::new()
        } else {
            format::size(row.size)
        },
        date(row.modified.0),
        date(row.created.0),
    ]
}

/// The texts of a row, and under them the line its file was found by.
pub(crate) fn texts<'a>(
    ui: &egui::Ui,
    look: &Look,
    edges: &[f32],
    rect: Rect,
    cells: impl IntoIterator<Item = &'a str>,
    line: Option<&MatchLine>,
    selected: bool,
) {
    // The cells are on the row's first line.
    let top = Rect::from_min_size(rect.min, Vec2::new(rect.width(), look.line));
    if let Some(found) = line {
        let under = top.translate(Vec2::new(0.0, look.line));
        crate::match_line(
            ui,
            under.shrink2(Vec2::new(16.0, 0.0)),
            found,
            &look.font,
            [look.weak, look.text],
        );
    }
    for (c, text) in cells.into_iter().enumerate() {
        let cell = cell(top, edges, c);
        // A selected row is in full text color: its fill is made for that
        // color.
        let color = if c == 0 || selected {
            look.text
        } else {
            look.weak
        };
        ui.painter_at(cell.shrink2(Vec2::new(4.0, 0.0))).text(
            cell.left_center() + Vec2::new(4.0, 0.0),
            Align2::LEFT_CENTER,
            text,
            look.font.clone(),
            color,
        );
    }
}
