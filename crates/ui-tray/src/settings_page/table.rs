//! Rows of a page whose cells stand below each other, with a line between
//! rows. What belongs to a row and is not a cell is drawn after it, as
//! anything else on the page. Where the page is too narrow for the columns,
//! the cells of a row follow one another and wrap.

use eframe::egui::{self, RichText};

use super::{NAME_WIDTH, line};

/// The space between two columns.
const APART: f32 = 20.0;
const HEADING_SIZE: f32 = 13.0;
/// The space between a line and a row, beside the spacing of the page.
const ROOM: f32 = 1.0;

pub(super) struct Table {
    id: egui::Id,
    /// The widths of the columns in the frame before.
    known: Vec<f32>,
    widths: Vec<f32>,
    /// Where the columns start; `None` where they do not fit.
    starts: Option<Vec<f32>>,
}

impl Table {
    /// A table with the names of its columns above it. `""`: a column
    /// without a name.
    pub(super) fn new(ui: &mut egui::Ui, id: &str, headings: &[&str]) -> Self {
        let id = ui.make_persistent_id(id);
        let known: Vec<f32> = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        let mut table = Self {
            id,
            starts: starts(&known, ui.available_width()),
            known,
            widths: Vec::new(),
        };
        if table.starts.is_some() {
            ui.horizontal_wrapped(|ui| {
                table.cells(ui, |row, ui| {
                    for heading in headings {
                        row.cell(ui, |ui| {
                            // An empty label counts as a new line in a row.
                            if !heading.is_empty() {
                                ui.label(RichText::new(*heading).size(HEADING_SIZE).weak());
                            }
                        });
                    }
                });
            });
        }
        table
    }

    /// Whether the columns fit, so that their names are shown.
    pub(super) fn named(&self) -> bool {
        self.starts.is_some()
    }

    /// A row, below a line.
    pub(super) fn row<T>(
        &mut self,
        ui: &mut egui::Ui,
        draw: impl FnOnce(&mut Row<'_>, &mut egui::Ui) -> T,
    ) -> T {
        ui.separator();
        ui.add_space(ROOM);
        let given = line(ui, |ui| self.cells(ui, draw));
        ui.add_space(ROOM);
        given
    }

    /// Draws the cells of a line already begun.
    fn cells<T>(
        &mut self,
        ui: &mut egui::Ui,
        draw: impl FnOnce(&mut Row<'_>, &mut egui::Ui) -> T,
    ) -> T {
        let left = ui.cursor().min.x;
        let mut row = Row {
            table: self,
            left,
            at: 0,
        };
        draw(&mut row, ui)
    }

    /// After the last row: keeps the widths for the next frame.
    pub(super) fn end(self, ui: &egui::Ui) {
        if self.widths != self.known {
            ui.data_mut(|d| d.insert_temp(self.id, self.widths));
            ui.ctx().request_discard("columns");
        }
    }
}

/// Where columns of these widths start. `None` when they are wider than
/// what is there.
fn starts(widths: &[f32], there: f32) -> Option<Vec<f32>> {
    let place = |first: f32| {
        let mut starts = Vec::with_capacity(widths.len());
        let mut x = 0.0;
        for (i, width) in widths.iter().enumerate() {
            starts.push(x);
            let taken = width + APART;
            x += if i == 0 { taken.max(first) } else { taken };
        }
        (x - APART <= there).then_some(starts)
    };
    // The second column stands where the values of the page do.
    place(NAME_WIDTH).or_else(|| place(0.0))
}

pub(super) struct Row<'a> {
    table: &'a mut Table,
    left: f32,
    at: usize,
}

impl Row<'_> {
    pub(super) fn cell<T>(
        &mut self,
        ui: &mut egui::Ui,
        draw: impl FnOnce(&mut egui::Ui) -> T,
    ) -> T {
        let at = self.at;
        self.at += 1;
        let start = self.table.starts.as_ref().and_then(|s| s.get(at));
        if let Some(start) = start {
            let room = self.left + start - ui.cursor().min.x;
            ui.add_space(room.max(0.0));
        }
        let from = ui.cursor().min;
        let given = draw(ui);
        let to = ui.cursor().min;
        // One that went on in the next line is wider than the page.
        let width = if to.y > from.y + 1.0 || to.x < from.x {
            f32::INFINITY
        } else {
            (to.x - from.x - ui.spacing().item_spacing.x).max(0.0)
        };
        let widths = &mut self.table.widths;
        if widths.len() <= at {
            widths.resize(at + 1, 0.0);
        }
        widths[at] = widths[at].max(width);
        given
    }

    /// A cell of text, cut where it is wider than `most`.
    pub(super) fn text(&mut self, ui: &mut egui::Ui, text: RichText, most: f32) -> egui::Response {
        self.cell(ui, |ui| {
            if text_width(ui, &text) <= most {
                return ui.label(text);
            }
            ui.scope(|ui| {
                ui.set_max_width(most.min(ui.available_width()));
                ui.add(egui::Label::new(text).truncate())
            })
            .inner
        })
    }
}

impl Row<'_> {
    /// A number, at the right edge of its column. Without names above the
    /// columns, `long` says what is counted too.
    pub(super) fn number(&mut self, ui: &mut egui::Ui, short: &str, long: &str) {
        let text = |t: &str| RichText::new(t).weak();
        let widest = self.table.known.get(self.at).copied().unwrap_or(0.0);
        let named = self.table.named();
        self.cell(ui, |ui| {
            if named {
                let room = widest - text_width(ui, &text(short));
                ui.add_space(room.max(0.0));
                ui.label(text(short));
            } else {
                ui.label(text(long));
            }
        });
    }
}

fn text_width(ui: &egui::Ui, text: &RichText) -> f32 {
    let text = egui::WidgetText::from(text.clone());
    let extend = Some(egui::TextWrapMode::Extend);
    text.into_galley(ui, extend, f32::INFINITY, egui::TextStyle::Body)
        .size()
        .x
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Rect, pos2, vec2};

    const ROWS: [[&str; 3]; 2] = [
        ["C:\\", "Drive, added automatically", "Up to date"],
        ["\\\\server\\share", "Network folder", "Sign-in needed"],
    ];

    /// Where the cells and the button of each row are, once the widths are
    /// known.
    fn drawn(width: f32) -> (Vec<Vec<Rect>>, bool) {
        let ctx = egui::Context::default();
        let (mut rows, mut named) = (Vec::new(), false);
        for _ in 0..4 {
            rows.clear();
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 600.0))),
                ..Default::default()
            };
            let _ = ctx.run_ui(input, |ui| {
                rows.clear();
                let mut table = Table::new(ui, "test", &["Location", "Kind", "Status", ""]);
                named = table.named();
                for texts in ROWS {
                    let row = table.row(ui, |row, ui| {
                        let mut cells: Vec<Rect> = texts
                            .iter()
                            .map(|t| row.text(ui, RichText::new(*t), 300.0).rect)
                            .collect();
                        cells.push(row.cell(ui, |ui| ui.button("Remove")).rect);
                        cells
                    });
                    rows.push(row);
                }
                table.end(ui);
            });
        }
        (rows, named)
    }

    #[test]
    fn the_cells_of_a_column_start_at_the_same_place() {
        let (rows, named) = drawn(1100.0);
        assert!(named);
        for (a, b) in rows[0].iter().zip(&rows[1]) {
            assert!((a.left() - b.left()).abs() < 0.5, "{a} {b}");
        }
        assert!((rows[0][1].left() - rows[0][0].left() - NAME_WIDTH).abs() < 0.5);
        // The buttons come right after the widest status.
        let status = rows[1][2].right().max(rows[0][2].right());
        assert!((rows[0][3].left() - status - APART).abs() < 1.0);
    }

    #[test]
    fn without_room_for_the_columns_the_cells_wrap_inside_the_page() {
        let (rows, named) = drawn(240.0);
        assert!(!named);
        for cell in rows.iter().flatten() {
            assert!(cell.right() <= 240.5, "{cell}");
        }
        assert!(rows[0][3].center().y > rows[0][0].bottom(), "{:?}", rows[0]);
    }

    #[test]
    fn a_long_text_is_cut() {
        let ctx = egui::Context::default();
        let mut cut = Rect::NOTHING;
        let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
            let mut table = Table::new(ui, "long", &["", ""]);
            let long = RichText::new("a long name ".repeat(40));
            cut = table.row(ui, |row, ui| row.text(ui, long, 200.0)).rect;
        });
        assert!(cut.width() <= 200.5, "{cut}");
    }
}
