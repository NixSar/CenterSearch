//! Text and Markdown in the preview pane: only what is in view is laid out
//! and drawn. Where the view stands is kept in
//! [`ui_tray::preview_scroll`].

use std::sync::Arc;

use eframe::egui::text::{CCursor, LayoutJob};
use eframe::egui::{
    self, Align, Color32, FontId, Galley, Label, Layout, Rect, Sense, Stroke, TextFormat,
    TextStyle, Ui, UiBuilder, Vec2, pos2,
};
use preview::markdown::{Block, Document, Kind, Span, may_open};
use ui_tray::preview_pane::{FirstMatch, Pane, Text};
use ui_tray::preview_scroll::Place;

/// The scroll bar's width with the space beside it, and its handle's least
/// height, in points.
const BAR: f32 = 12.0;
const HANDLE: f32 = 24.0;
/// How far a list, a quote and a cell's or code's text are moved in.
const INDENT: f32 = 20.0;
const QUOTE: f32 = 12.0;
const INSIDE: f32 = 6.0;
/// Laid under what was looked for, and how much of the text is shown above
/// the first match, in points.
const FOUND: Color32 = Color32::from_rgba_premultiplied(100, 80, 0, 90);
const ABOVE: f32 = 60.0;

/// Where the view stands in the text shown.
pub struct TextView {
    /// A Markdown file is shown as its source.
    pub source: bool,
    place: Place,
    /// The text it is about, by its number.
    number: u64,
    /// How far down the whole the view is, of 1.
    whole: f32,
    /// The other view of the same text was chosen: it begins at about the
    /// same place.
    switched: bool,
    /// The search whose first match was gone to, by its number.
    look: u64,
    /// The view goes to the first match of this item once it is loaded.
    aim: bool,
}

impl TextView {
    pub fn new(source: bool) -> Self {
        Self {
            source,
            place: Place::default(),
            number: 0,
            whole: 0.0,
            switched: false,
            look: 0,
            aim: false,
        }
    }

    /// "Formatted" and "Source", for a Markdown file.
    pub fn buttons(&mut self, ui: &mut Ui, pane: &Pane) {
        if !pane.text().is_some_and(|text| text.markdown) {
            return;
        }
        let before = self.source;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.source, false, "Formatted");
            ui.selectable_value(&mut self.source, true, "Source");
        });
        if self.source != before {
            self.switched = true;
        }
    }

    /// Draws the text in `space`. A link that was clicked is returned.
    pub fn show(&mut self, ui: &mut Ui, pane: &mut Pane, space: Rect) -> Option<String> {
        let (number, parts, formatted) = pane
            .text()
            .map(|text| (text.number, text.parts, text.markdown && !self.source))?;
        if parts == 0 {
            ui.weak("The file is empty.");
            return None;
        }
        if formatted {
            pane.need_document();
        }
        let count = pane.text().map_or(0, |text| {
            if formatted {
                text.document().map_or(0, |d| d.blocks.len())
            } else {
                parts as usize
            }
        });
        if self.number != number {
            self.switched = false;
        }
        if formatted && pane.text().is_none_or(|text| text.document().is_none()) {
            waiting(ui, space);
            return None;
        }
        let (look, first) = pane.first_match(formatted);
        if self.look != look && first == FirstMatch::Awaited && self.number != number {
            waiting(ui, space);
            return None;
        }
        if self.number != number {
            self.place = Place::default();
            self.aim = false;
        } else if self.switched {
            self.place = Place::at(self.whole, count);
        }
        self.number = number;
        self.switched = false;
        if self.look != look && first != FirstMatch::Awaited {
            self.look = look;
            if let FirstMatch::In(item) = first {
                self.place = Place::to(item, 0.0);
                self.aim = true;
            }
        }
        let area = space.with_max_x(space.right() - BAR);
        let mut inside = ui.new_child(
            UiBuilder::new()
                .id_salt(("preview-text", number, formatted))
                .max_rect(area)
                .layout(Layout::top_down(Align::Min)),
        );
        inside.set_clip_rect(ui.clip_rect().intersect(space.expand(2.0)));
        if ui.rect_contains_pointer(space) {
            let by = -ui.input(|i| i.smooth_scroll_delta().y);
            self.place.move_by(by);
            self.aim &= by == 0.0;
        }
        let mut clicked = None;
        let last = {
            let text = pane.text()?;
            let drawn = Drawn {
                text,
                document: text.document().filter(|_| formatted),
                width: area.width(),
            };
            if self.aim
                && let Some(y) = drawn.first_match(&inside, self.place.item)
            {
                self.place = Place::to(self.place.item, y - ABOVE);
                self.aim = false;
            }
            let height = &mut |item: usize| drawn.height(&inside, item);
            self.place.settle(count, area.height(), height);
            let mut top = area.top() - self.place.y;
            let mut item = self.place.item;
            while item < count && top < area.bottom() {
                match drawn.height(&inside, item) {
                    Some(high) => {
                        let at = pos2(area.left(), top);
                        clicked = drawn.draw(&mut inside, item, at, high).or(clicked);
                        top += high;
                    }
                    None => {
                        let left = Rect::from_min_max(pos2(area.left(), top), area.max);
                        waiting(&mut inside, left);
                        break;
                    }
                }
                item += 1;
            }
            let height = &mut |item: usize| drawn.height(&inside, item);
            let span = self.place.span(count, area.height(), height);
            self.bar(ui, space, span, count);
            item.max(self.place.item + 1) - 1
        };
        if !formatted {
            pane.need_parts(self.place.item as u32, last as u32);
        }
        clicked
    }

    /// The scroll bar at the right, while not all of it fits.
    fn bar(&mut self, ui: &mut Ui, space: Rect, (from, to): (f32, f32), count: usize) {
        self.whole = from;
        if to - from >= 0.999 {
            return;
        }
        let track = space.with_min_x(space.right() - BAR + 4.0);
        let handle =
            (track.height() * (to - from)).clamp(HANDLE.min(track.height()), track.height());
        // The way of the handle stands for the way of the view.
        let way = (track.height() - handle).max(1.0);
        let most = (1.0 - (to - from)).max(f32::EPSILON);
        let top = track.top() + way * (from / most).min(1.0);
        let shape = Rect::from_min_size(pos2(track.left(), top), Vec2::new(track.width(), handle));
        let id = ui.id().with("preview-bar");
        let response = ui.interact(track, id, Sense::click_and_drag());
        if let Some(at) = response.interact_pointer_pos()
            && (response.dragged() || response.clicked())
        {
            // Held where it was taken hold of; a click beside it moves its
            // middle there.
            let held = ui.input(|i| i.pointer.press_origin());
            let taken = response.drag_started() || response.clicked();
            let grip = ui.data_mut(|data| {
                let grip = data.get_temp_mut_or_insert_with(id, || handle / 2.0);
                if taken {
                    *grip = held
                        .filter(|p| shape.contains(*p))
                        .map_or(handle / 2.0, |p| p.y - shape.top());
                }
                *grip
            });
            let share = ((at.y - grip - track.top()) / way).clamp(0.0, 1.0);
            let whole = if share >= 1.0 { 1.0 } else { share * most };
            self.place = Place::at(whole, count);
            self.aim = false;
            ui.ctx().request_repaint();
        }
        let look = ui.style().interact(&response);
        ui.painter()
            .rect_filled(track, 3.0, ui.visuals().extreme_bg_color);
        ui.painter().rect_filled(shape, 3.0, look.fg_stroke.color);
    }
}

fn waiting(ui: &mut Ui, space: Rect) {
    let size = Vec2::splat(20.0);
    let at = Rect::from_center_size(space.center_top() + Vec2::new(0.0, 24.0), size);
    egui::Spinner::new().paint_at(ui, at);
}

/// The text of one frame.
struct Drawn<'a> {
    text: &'a Text,
    /// Set when it is shown formatted.
    document: Option<&'a Document>,
    width: f32,
}

impl<'a> Drawn<'a> {
    fn source(&self, ui: &Ui, part: usize) -> Option<Arc<Galley>> {
        let text = self.text.part(part as u32)?;
        let font = TextStyle::Monospace.resolve(ui.style());
        let mut job = LayoutJob::default();
        job.wrap.max_width = self.width;
        let look = TextFormat::simple(font, ui.visuals().text_color());
        let marks = self.text.marks(part as u32);
        append(
            &mut job,
            text,
            0,
            marks,
            &look,
            ui.visuals().strong_text_color(),
        );
        Some(ui.painter().layout_job(job))
    }

    fn laid(&self, ui: &Ui, block: &'a Block, item: usize) -> Laid<'a> {
        let marks = |text: usize| self.text.block_marks(item, text);
        Laid::new(ui, block, self.width, &marks)
    }

    /// How far below an item's top its first match is; `None` while it is
    /// not loaded.
    fn first_match(&self, ui: &Ui, item: usize) -> Option<f32> {
        let line = |galley: &Galley, text: &str, marks: &[(usize, usize)]| {
            let at = marks.first().and_then(|(at, _)| text.get(..*at));
            let letter = CCursor::new(at.unwrap_or_default().chars().count());
            galley.pos_from_cursor(letter).top()
        };
        let Some(document) = self.document else {
            let galley = self.source(ui, item)?;
            let text = self.text.part(item as u32)?;
            return Some(line(&galley, text, self.text.marks(item as u32)));
        };
        let Some(n) = self.text.text_marked(item) else {
            return Some(0.0);
        };
        let laid = self.laid(ui, document.blocks.get(item)?, item);
        let piece = laid.pieces.get(n)?;
        let text: String = piece.spans.iter().map(|span| span.text.as_str()).collect();
        Some(piece.at.y + line(&piece.galley, &text, self.text.block_marks(item, n)))
    }

    /// An item's height; `None` while it is not loaded.
    fn height(&self, ui: &Ui, item: usize) -> Option<f32> {
        match self.document {
            Some(document) => {
                let block = document.blocks.get(item)?;
                Some(self.laid(ui, block, item).height)
            }
            // The last part is empty when the one before ends the file.
            None if item > 0 && self.text.part(item as u32) == Some("") => Some(0.0),
            None => self.source(ui, item).map(|galley| galley.size().y),
        }
    }

    /// Draws an item. A link that was clicked is returned.
    fn draw(&self, ui: &mut Ui, item: usize, at: egui::Pos2, high: f32) -> Option<String> {
        if high <= 0.0 {
            return None;
        }
        let Some(document) = self.document else {
            let galley = self.source(ui, item)?;
            label(ui, (self.text.number, item, 0), at, galley);
            return None;
        };
        let block = document.blocks.get(item)?;
        let laid = self.laid(ui, block, item);
        let id = (self.text.number, item);
        draw_block(
            ui,
            id,
            block,
            laid,
            &document.links,
            Rect::from_min_size(at, Vec2::new(self.width, high)),
        )
    }
}

/// A block of the help, at its full height below what was drawn before.
/// `id`: the topic and the block's place in it.
pub fn block(ui: &mut Ui, block: &Block, id: (usize, usize)) {
    let laid = Laid::new(ui, block, ui.available_width(), &|_| &[]);
    let size = Vec2::new(ui.available_width(), laid.height);
    let (space, _) = ui.allocate_exact_size(size, Sense::hover());
    if ui.is_rect_visible(space) {
        // Texts of files count up from 1.
        let id = (u64::MAX - id.0 as u64, id.1);
        draw_block(ui, id, block, laid, &[], space);
    }
}

/// Draws a block in `space`. `id`: its text and its place there. A link that
/// was clicked is returned.
fn draw_block(
    ui: &mut Ui,
    id: (u64, usize),
    block: &Block,
    laid: Laid,
    links: &[String],
    space: Rect,
) -> Option<String> {
    let (at, high) = (space.min, space.height());
    let line = ui.visuals().widgets.noninteractive.bg_stroke;
    let weak = ui.visuals().weak_text_color();
    for quote in 0..block.quotes {
        let x = at.x + f32::from(quote) * QUOTE + 2.0;
        let bar = Stroke::new(2.0_f32, weak);
        ui.painter().vline(x, at.y..=at.y + high, bar);
    }
    if let Some(marker) = laid.marker {
        let place = at + Vec2::new(laid.left - 6.0 - marker.size().x, laid.top);
        ui.painter().galley(place, marker, weak);
    }
    let body = Rect::from_min_max(
        at + Vec2::new(laid.left, laid.top),
        pos2(space.right(), at.y + high - laid.under),
    );
    match block.kind {
        Kind::Rule => {
            let y = body.center().y;
            ui.painter().hline(body.x_range(), y, line);
        }
        Kind::Code => {
            let color = ui.visuals().extreme_bg_color;
            ui.painter().rect_filled(body, 3.0, color);
        }
        Kind::Row { head, columns, .. } => {
            if head {
                let color = ui.visuals().faint_bg_color;
                ui.painter().rect_filled(body, 0.0, color);
            }
            let wide = body.width() / columns.max(1) as f32;
            // Of a table with very many columns the lines are left out.
            for column in (0..=columns).take(100) {
                let x = body.left() + wide * column as f32;
                ui.painter().vline(x, body.y_range(), line);
            }
            ui.painter().hline(body.x_range(), body.bottom(), line);
            if head {
                ui.painter().hline(body.x_range(), body.top(), line);
            }
        }
        Kind::Text | Kind::Heading(_) => {}
    }
    let mut clicked = None;
    for (n, piece) in laid.pieces.into_iter().enumerate() {
        let place = at + piece.at;
        let galley = Arc::clone(&piece.galley);
        let mut response = label(ui, (id.0, id.1, n), place, piece.galley);
        // The fonts have one weight: bold is drawn once more, a little
        // to the right.
        if let Some(bold) = piece.bold {
            let place = place + Vec2::new(0.6, 0.0);
            ui.painter().galley(place, bold, Color32::TRANSPARENT);
        }
        let pointer = response.hover_pos().or(response.interact_pointer_pos());
        let link = pointer
            .and_then(|pointer| link_at(&galley, pointer - place, piece.spans))
            .and_then(|link| links.get(link as usize))
            // The program that read the file is not relied on.
            .filter(|link| may_open(link));
        if let Some(link) = link {
            if response.clicked() {
                clicked = Some(link.clone());
            }
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            response = response.on_hover_text(link);
        }
        let _ = response;
    }
    clicked
}

/// Text that can be selected, its top left at `at`. `id` is all it is known
/// by, so what is selected stays so while other items come into view.
fn label(
    ui: &mut Ui,
    id: (u64, usize, usize),
    at: egui::Pos2,
    galley: Arc<Galley>,
) -> egui::Response {
    let place = Rect::from_min_size(at, galley.size().max(Vec2::splat(1.0)));
    let look = UiBuilder::new()
        .global_scope(true)
        .id_salt(("preview-label", id))
        .max_rect(place)
        .layout(Layout::top_down(Align::Min));
    let mut inside = ui.new_child(look);
    inside.add(Label::new(galley).selectable(true).sense(Sense::click()))
}

/// The link of the letter at `at`, measured from the text's top left.
fn link_at(galley: &Galley, at: Vec2, spans: &[Span]) -> Option<u32> {
    let on = |row: &egui::epaint::text::PlacedRow| row.rect().contains(at.to_pos2());
    if !galley.rows.iter().any(on) {
        return None;
    }
    let letter = galley.cursor_from_pos(at).index;
    let mut end = 0;
    for span in spans {
        end += span.text.chars().count();
        if letter < end {
            return span.link;
        }
    }
    None
}

/// One text of a block: a paragraph, or a cell of a table's row.
struct Piece<'a> {
    at: Vec2,
    galley: Arc<Galley>,
    /// Only its bold text, the rest without a color.
    bold: Option<Arc<Galley>>,
    spans: &'a [Span],
}

/// Where the matches in each text of a block are, in bytes.
type Marks<'m> = &'m dyn Fn(usize) -> &'m [(usize, usize)];

/// Appends a text that begins at `from` in the whole that `marks` are
/// places of.
fn append(
    job: &mut LayoutJob,
    text: &str,
    from: usize,
    marks: &[(usize, usize)],
    look: &TextFormat,
    marked: Color32,
) {
    let mut done = 0;
    for (start, end) in marks {
        let within = |at: usize| at.saturating_sub(from).clamp(done, text.len());
        let (start, end) = (within(*start), within(*end));
        if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
            job.append(&text[done..start], 0.0, look.clone());
            let mut found = look.clone();
            found.background = FOUND;
            found.color = marked;
            job.append(&text[start..end], 0.0, found);
            done = end;
        }
    }
    job.append(&text[done..], 0.0, look.clone());
}

/// A block's texts and measures, from its top left.
struct Laid<'a> {
    left: f32,
    top: f32,
    under: f32,
    height: f32,
    marker: Option<Arc<Galley>>,
    pieces: Vec<Piece<'a>>,
}

impl<'a> Laid<'a> {
    /// `marks`: where the matches in each of its texts are.
    fn new(ui: &Ui, block: &'a Block, width: f32, marks: Marks) -> Self {
        let body = TextStyle::Body.resolve(ui.style()).size;
        let left = f32::from(block.quotes) * QUOTE + f32::from(block.lists) * INDENT;
        // Some room for the text is left however deep it is.
        let left = left.min((width - 60.0).max(0.0));
        let room = width - left;
        let (size, top, under) = match block.kind {
            Kind::Heading(level) => {
                let larger = [1.7, 1.4, 1.2, 1.1, 1.0, 1.0][usize::from(level.clamp(1, 6)) - 1];
                (body * larger, body * 0.5, body * 0.4)
            }
            // The rows of a table touch.
            Kind::Row { .. } => (body, 0.0, 0.0),
            _ if block.lists > 0 => (body, 0.0, body * 0.25),
            _ => (body, 0.0, body * 0.6),
        };
        let heading = matches!(block.kind, Kind::Heading(_));
        let mut pieces = Vec::new();
        let mut high = match &block.kind {
            Kind::Rule => body * 0.5,
            Kind::Row {
                head,
                columns,
                cells,
            } => {
                let wide = room / (*columns).max(1) as f32;
                let mut high = body;
                for (column, cell) in cells.iter().enumerate() {
                    let at = Vec2::new(left + wide * column as f32 + INSIDE, INSIDE / 2.0);
                    let inside = (wide - INSIDE * 2.0).max(8.0);
                    let piece = Piece::new(ui, cell, size, inside, *head, at, marks(column));
                    high = high.max(piece.galley.size().y);
                    pieces.push(piece);
                }
                high + INSIDE
            }
            Kind::Code => {
                let at = Vec2::new(left + INSIDE, top + INSIDE);
                let inside = (room - INSIDE * 2.0).max(8.0);
                let piece = Piece::new(ui, &block.spans, size, inside, false, at, marks(0));
                let high = piece.galley.size().y + INSIDE * 2.0;
                pieces.push(piece);
                high
            }
            Kind::Text | Kind::Heading(_) => {
                let at = Vec2::new(left, top);
                let piece = Piece::new(ui, &block.spans, size, room, heading, at, marks(0));
                let high = piece.galley.size().y;
                pieces.push(piece);
                high
            }
        };
        let marker = (!block.marker.is_empty()).then(|| {
            let color = ui.visuals().text_color();
            let font = FontId::proportional(body);
            let marker = ui
                .painter()
                .layout_no_wrap(block.marker.clone(), font, color);
            high = high.max(marker.size().y);
            marker
        });
        Self {
            left,
            top,
            under,
            height: top + high + under,
            marker,
            pieces,
        }
    }
}

impl<'a> Piece<'a> {
    fn new(
        ui: &Ui,
        spans: &'a [Span],
        size: f32,
        width: f32,
        all_bold: bool,
        at: Vec2,
        marks: &[(usize, usize)],
    ) -> Self {
        let is_bold = |span: &Span| all_bold || span.bold;
        let look = ui.visuals();
        let code_size = size * TextStyle::Monospace.resolve(ui.style()).size
            / TextStyle::Body.resolve(ui.style()).size;
        let job = |only_bold: bool| {
            let mut job = LayoutJob::default();
            job.wrap.max_width = width;
            let mut from = 0;
            for span in spans {
                let color = match span.link {
                    _ if only_bold && !is_bold(span) => Color32::TRANSPARENT,
                    Some(_) => look.hyperlink_color,
                    None if is_bold(span) => look.strong_text_color(),
                    None => look.text_color(),
                };
                let font = if span.code {
                    FontId::monospace(code_size)
                } else {
                    FontId::proportional(size)
                };
                let mut format = TextFormat::simple(font, color);
                format.italics = span.italic;
                if !only_bold {
                    if span.code {
                        format.background = look.extreme_bg_color;
                    }
                    if span.struck {
                        format.strikethrough = Stroke::new(1.0_f32, color);
                    }
                    if span.link.is_some() {
                        format.underline = Stroke::new(1.0_f32, color);
                    }
                }
                // Drawn once more for its weight alone.
                let marks = if only_bold { &[] } else { marks };
                append(
                    &mut job,
                    &span.text,
                    from,
                    marks,
                    &format,
                    look.strong_text_color(),
                );
                from += span.text.len();
            }
            ui.painter().layout_job(job)
        };
        Self {
            at,
            galley: job(false),
            bold: spans.iter().any(is_bold).then(|| job(true)),
            spans,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;
    use std::time::Instant;

    use core_protocol::message::{
        FoundBy, MarkTerm, MatchLine, ResultRow, RowOpen, SearchText, ServiceReply, Timestamp,
        TrayRequest,
    };
    use preview::{Ask, Told};
    use ui_tray::preview_pane::{Draws, Subject};

    use super::*;

    /// Answers as the program would, from memory.
    struct Program {
        parts: u32,
        document: Option<Document>,
        tells: RefCell<VecDeque<(Told, Vec<u8>)>>,
        asked: Rc<RefCell<Vec<u32>>>,
    }

    impl Draws for Program {
        fn ask(&self, ask: Ask, _bytes: Vec<u8>) {
            let mut tells = self.tells.borrow_mut();
            match ask {
                Ask::Open { .. } => tells.push_back((
                    Told::Text {
                        parts: self.parts,
                        markdown: self.document.is_some(),
                    },
                    Vec::new(),
                )),
                Ask::Text { part } => {
                    self.asked.borrow_mut().push(part);
                    let text = format!("part {part}: a line that is long enough to be wrapped\n");
                    tells.push_back((Told::TextPart { part }, text.repeat(300).into_bytes()));
                }
                Ask::Find { .. } => {
                    let found = Told::Found {
                        found: vec![self.parts - 1],
                        scans: Vec::new(),
                        done: true,
                    };
                    tells.push_back((found, Vec::new()));
                }
                Ask::Markdown => {
                    let document = preview::pack(self.document.as_ref().unwrap());
                    tells.push_back((Told::Markdown, document));
                }
                _ => {}
            }
        }

        fn told(&self) -> Option<(Told, Vec<u8>)> {
            self.tells.borrow_mut().pop_front()
        }
    }

    struct Test {
        ctx: egui::Context,
        pane: Pane,
        view: TextView,
        asked: Rc<RefCell<Vec<u32>>>,
        clicked: Option<String>,
        /// It was found by its text.
        by_text: bool,
    }

    const SPACE: Rect = Rect::from_min_max(pos2(0.0, 0.0), pos2(300.0, 400.0));

    impl Test {
        fn new(parts: u32, document: Option<Document>) -> Self {
            let asked = Rc::new(RefCell::new(Vec::new()));
            let of = Rc::clone(&asked);
            let pane = Pane::new(
                Box::new(move || {
                    Box::new(Program {
                        parts,
                        document: document.clone(),
                        tells: RefCell::default(),
                        asked: Rc::clone(&of),
                    })
                }),
                ui_tray::sound::speakers(),
                1.0,
            );
            Self {
                ctx: egui::Context::default(),
                pane,
                view: TextView::new(false),
                asked,
                clicked: None,
                by_text: false,
            }
        }

        /// One frame, drawn in memory: no window is opened.
        fn frame(&mut self, events: Vec<egui::Event>) -> Vec<egui::OutputCommand> {
            let subject = Subject {
                row: ResultRow {
                    name: "a.md".into(),
                    folder: "/notes".into(),
                    size: 10,
                    modified: Timestamp(1),
                    created: Timestamp(1),
                    is_dir: false,
                    hidden: false,
                    system: false,
                    cut: false,
                    offline: false,
                    open: RowOpen::Own,
                    line: self.by_text.then(MatchLine::default),
                },
                machine: None,
                search: SearchText::default(),
            };
            let input = egui::RawInput {
                screen_rect: Some(SPACE),
                events,
                ..egui::RawInput::default()
            };
            let (pane, view, clicked) = (&mut self.pane, &mut self.view, &mut self.clicked);
            let output = self.ctx.run_ui(input, |ui| {
                pane.update(Some(subject.clone()), (300, 400), Instant::now());
                if let Some(link) = view.show(ui, pane, SPACE) {
                    *clicked = Some(link);
                }
            });
            output.platform_output.commands
        }

        fn frames(&mut self, n: usize) {
            for _ in 0..n {
                self.frame(Vec::new());
            }
        }

        fn button(&mut self, pos: egui::Pos2, pressed: bool) {
            self.frame(vec![egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::NONE,
            }]);
        }

        fn click(&mut self, at: egui::Pos2) {
            self.frame(vec![egui::Event::PointerMoved(at)]);
            self.button(at, true);
            self.button(at, false);
        }

        fn copied(&mut self) -> Option<String> {
            let commands = self.frame(vec![egui::Event::Copy]);
            commands.into_iter().find_map(|command| match command {
                egui::OutputCommand::CopyText(text) => Some(text),
                _ => None,
            })
        }
    }

    #[test]
    fn only_the_parts_in_view_of_a_large_text_are_asked_for() {
        let mut t = Test::new(30_000, None);
        t.frames(4);
        assert_eq!(*t.asked.borrow(), [0, 1]);
        // Down the scroll bar, near its middle.
        t.click(pos2(296.0, 200.0));
        t.frames(4);
        let asked = t.asked.borrow().clone();
        assert!(asked.len() < 12, "{asked:?}");
        assert!(
            asked.iter().any(|part| (14_000..16_000).contains(part)),
            "{asked:?}"
        );
        assert!((0.4..0.6).contains(&t.view.whole), "{}", t.view.whole);
    }

    #[test]
    fn selected_text_is_copied_also_after_scrolling_into_the_next_part() {
        let mut t = Test::new(9, None);
        t.frames(4);
        while t.view.place.item == 0 {
            t.view.place.move_by(60.0);
            t.frame(Vec::new());
        }
        t.view.place.move_by(-100.0);
        t.frames(2);
        assert_eq!(t.view.place.item, 0);
        // The second part begins within the first 100 points.
        t.frame(vec![egui::Event::PointerMoved(pos2(5.0, 200.0))]);
        t.button(pos2(5.0, 200.0), true);
        t.frame(vec![egui::Event::PointerMoved(pos2(150.0, 260.0))]);
        t.button(pos2(150.0, 260.0), false);
        let selected = t.copied().expect("selected");
        assert!(selected.len() > 20, "{selected:?}");
        t.view.place.move_by(130.0);
        t.frames(2);
        assert_eq!(t.view.place.item, 1, "the first part left the view");
        assert_eq!(t.copied(), Some(selected));
    }

    fn markdown() -> Document {
        let span = |text: &str, link| Span {
            text: text.into(),
            link,
            bold: link.is_none(),
            ..Span::default()
        };
        let block = |kind, spans| Block {
            kind,
            spans,
            ..Block::default()
        };
        let row = Kind::Row {
            head: true,
            columns: 2,
            cells: vec![vec![span("a", None)], vec![span("b", None)]],
        };
        let mut blocks = vec![
            block(
                Kind::Text,
                vec![span("example", Some(0)), span(" file", Some(1))],
            ),
            block(Kind::Heading(1), vec![span("Heading", None)]),
            block(row, Vec::new()),
            block(Kind::Code, vec![span("code", None)]),
            block(Kind::Rule, Vec::new()),
        ];
        let deep = Block {
            lists: 12,
            quotes: 12,
            marker: "1.".into(),
            ..block(Kind::Text, vec![span(&"long text ".repeat(50), None)])
        };
        blocks.extend(vec![deep; 200]);
        Document {
            blocks,
            links: vec!["https://example.org/".into(), "file:///C:/a.exe".into()],
        }
    }

    /// Its text says what it was found by.
    fn found(t: &mut Test, text: &str) {
        t.by_text = true;
        t.frame(Vec::new());
        let asked = t.pane.take_outbox();
        let Some(TrayRequest::PreviewText { id, .. }) = asked.first() else {
            panic!("{asked:?}");
        };
        let terms = vec![MarkTerm {
            text: text.into(),
            case: false,
            accents: false,
        }];
        let found = FoundBy {
            terms,
            ..FoundBy::default()
        };
        t.pane
            .on_reply(&ServiceReply::PreviewText { id: *id, found });
        t.frames(5);
    }

    #[test]
    fn the_view_opens_at_the_first_match() {
        let mut t = Test::new(30, None);
        found(&mut t, "part 29");
        // With a little of what is before it.
        assert!((28..=29).contains(&t.view.place.item));
        assert!(!t.view.aim);
        assert!(!t.pane.text().unwrap().marks(29).is_empty());
        // Scrolled away, it stays there.
        t.view.place = Place::at(0.0, 30);
        t.frames(3);
        assert_eq!(t.view.place.item, 0);

        let mut document = markdown();
        document.blocks[60].spans[0].text = "word ".repeat(1000) + "invoice";
        let mut t = Test::new(1, Some(document));
        found(&mut t, "invoice");
        assert!(!t.view.aim);
        // Its line is far down the long block.
        assert_eq!(t.view.place.item, 60);
        assert!(t.view.place.y > 500.0, "{}", t.view.place.y);
        assert_eq!(t.pane.text().unwrap().text_marked(60), Some(0));
    }

    #[test]
    fn marks_are_laid_under_their_letters_across_spans() {
        let look = TextFormat::default();
        let mut job = LayoutJob::default();
        let marks = [(3, 8), (9, 20)];
        append(&mut job, "a rec", 0, &marks, &look, Color32::WHITE);
        append(&mut job, "u b \u{e7}d", 5, &marks, &look, Color32::WHITE);
        let marked: String = job
            .sections
            .iter()
            .filter(|s| s.format.background == FOUND)
            .map(|s| &job.text[s.byte_range.clone()])
            .collect();
        assert_eq!(
            (job.text.as_str(), marked.as_str()),
            ("a recu b \u{e7}d", "ecu b\u{e7}d")
        );
    }

    #[test]
    fn a_link_is_told_when_it_is_clicked_and_a_file_never() {
        let mut t = Test::new(1, Some(markdown()));
        t.frames(4);
        assert!(t.asked.borrow().is_empty(), "the source is not needed");
        t.click(pos2(65.0, 8.0));
        assert_eq!(t.clicked, None, "the address of a file");
        t.click(pos2(10.0, 8.0));
        assert_eq!(t.clicked.as_deref(), Some("https://example.org/"));
        t.clicked = None;
        t.click(pos2(200.0, 8.0));
        assert_eq!(t.clicked, None, "beside the text");
    }

    #[test]
    fn the_end_is_reached_and_the_source_is_shown_when_chosen() {
        let mut t = Test::new(3, Some(markdown()));
        t.frames(4);
        t.click(pos2(296.0, 399.0));
        t.frames(3);
        assert!(t.view.whole > 0.9, "{}", t.view.whole);
        t.view.source = true;
        t.view.switched = true;
        t.frames(4);
        assert!(t.asked.borrow().contains(&2), "about the same place");
        assert!(t.view.whole > 0.5, "{}", t.view.whole);
    }
}
