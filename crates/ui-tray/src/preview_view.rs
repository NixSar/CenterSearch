//! The preview pane beside the results: the file in focus, its name,
//! size, dates and folder, and the buttons for a PDF's pages and matches.
//! What it shows is decided in [`ui_tray::preview_pane`].

use std::time::{Duration, Instant};

use core_protocol::message::{MAX_PREVIEW_SIDE, ResultRow};
use core_protocol::sounds::MusicFacts;
use core_protocol::videos::VideoFacts;
use eframe::egui::{
    self, Align, Color32, Layout, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2,
};
use ui_tray::preview_pane::Subject;
use ui_tray::window_file::PREVIEW_WIDTH;
use ui_tray::{format, model, say};

use crate::Window;

/// The results keep at least this much of the window's width, in points.
pub(crate) const RESULTS: f32 = 200.0;
/// Laid over the words found on a page, and drawn around the lines found in
/// an image: the same in every theme, as a page or an image is.
const WORDS: Color32 = Color32::from_rgba_premultiplied(100, 80, 0, 90);
const LINES: [Color32; 2] = [Color32::BLACK, Color32::from_rgb(255, 200, 0)];

impl Window {
    /// Turns the pane on or off.
    pub(crate) fn toggle_preview(&mut self) {
        self.preview_on = !self.preview_on;
    }

    /// The file the pane shows: the paired computer's row clicked last, or
    /// the main list's row in focus.
    fn preview_subject(&self) -> Option<Subject> {
        if !self.model.searching() {
            return None;
        }
        let peers = &self.model.peers;
        let (row, machine) = match peers.selection.focus().and_then(|i| peers.get(i)) {
            Some((machine, row)) => (row.clone(), Some(machine.to_owned())),
            None => {
                let i = self.selection.focus()?;
                match self.model.row(i) {
                    Some(row) => (row.clone(), None),
                    // The row has not arrived again after a refresh.
                    None => return self.preview.subject().cloned(),
                }
            }
        };
        Some(Subject {
            row,
            machine,
            search: self.model.search_text(),
        })
    }

    /// The pane to the right of the results; nothing while it is off.
    pub(crate) fn preview_pane(&mut self, ui: &mut egui::Ui) {
        let whole = ui.available_rect_before_wrap();
        let [least, _, most] = PREVIEW_WIDTH;
        // In a small window the open history pane leaves no room for both.
        let no_room = self.searches.on && whole.width() < RESULTS + least;
        if !self.preview_on || !self.on_search() || no_room {
            self.preview.clear();
            self.send_for_preview();
            self.preview_texture = None;
            return;
        }
        let room = (whole.width() - RESULTS).clamp(least, most);
        let width = self.preview_width.min(room);
        egui::Panel::right("preview")
            .resizable(false)
            .exact_size(width)
            .show_inside(ui, |ui| self.preview_contents(ui));
        // Its left edge is dragged, as the edges of the columns are.
        let edge = Rect::from_center_size(
            pos2(whole.right() - width, whole.center().y),
            Vec2::new(8.0, whole.height()),
        );
        let response = ui.interact(edge, ui.id().with("preview-edge"), Sense::drag());
        // Linux: see the columns' edges.
        if cfg!(windows) && (response.hovered() || response.dragged()) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        if response.dragged()
            && let Some(at) = response.interact_pointer_pos()
        {
            self.preview_width = (whole.right() - at.x).clamp(least, room);
        }
    }

    fn preview_contents(&mut self, ui: &mut egui::Ui) {
        let subject = self.preview_subject();
        if let Some(subject) = &subject {
            details(ui, subject, self.preview.video(), self.preview.music());
            ui.add_space(4.0);
        }
        let shown = subject.is_some();
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            if shown {
                self.preview_buttons(ui);
                self.video_controls(ui);
                self.preview_text.buttons(ui, &self.preview);
                if self.preview.sound_gone() {
                    say::error(
                        ui,
                        "The sound device was disconnected. Connect one, then press Play to go on from here.",
                    );
                }
                if let Some(note) = self.preview.note() {
                    say::warning(ui, note);
                }
            }
            let space = ui.available_rect_before_wrap();
            let scale = ui.ctx().pixels_per_point();
            let side = |points: f32| (points.max(1.0) * scale) as u32;
            let most = ui.input(|i| i.max_texture_side) as u32;
            let most = most.min(MAX_PREVIEW_SIDE);
            let room = (
                side(space.width()).min(most),
                side(space.height()).min(most),
            );
            let locked = self.model.status.as_ref();
            let locked = locked.is_some_and(|status| status.images.locked);
            self.preview.set_locked(locked);
            let again = self.preview.update(subject, room, Instant::now());
            if let Some(after) = again {
                ui.ctx()
                    .request_repaint_after(after + Duration::from_millis(5));
            }
            let mut inside = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(space)
                    .layout(Layout::top_down(Align::Center)),
            );
            if shown {
                self.preview_picture(&mut inside, space);
            } else {
                inside.weak("Select a file to preview it.");
            }
        });
        self.send_for_preview();
        // Nobody to ask: the pane does without, or says so.
        if self.model.connection != model::Connection::Connected {
            self.preview.disconnected();
        }
    }

    fn send_for_preview(&mut self) {
        for request in self.preview.take_outbox() {
            self.link.send(request);
        }
    }

    fn preview_picture(&mut self, ui: &mut egui::Ui, space: Rect) {
        if let Some(problem) = self.preview.problem() {
            say::error(ui, problem);
            return;
        }
        if self.preview.text().is_some() {
            self.preview_texture = None;
            let clicked = self.preview_text.show(ui, &mut self.preview, space);
            if let Some(link) = clicked {
                self.confirm_link = Some((link, true));
            }
            // It asks for the parts in view.
            self.send_for_preview();
            return;
        }
        let Some(picture) = self.preview.picture() else {
            self.preview_texture = None;
            if self.preview.no_cover() {
                let side = space.size().min_elem().clamp(1.0, NOTE);
                let at = Rect::from_center_size(space.center(), Vec2::splat(side));
                note(ui, at);
                if self.preview.can_play() {
                    self.click_to_play(ui, at);
                }
                return;
            }
            if self.preview.loading() {
                ui.add_space(space.height() / 3.0);
                ui.spinner();
                ui.weak("Loading…");
            }
            return;
        };
        let number = picture.number;
        let old = self.preview_texture.take();
        let (_, texture) = match old {
            Some((number, texture)) if number == picture.number => (number, texture),
            _ => {
                let size = [picture.width as usize, picture.height as usize];
                let image = egui::ColorImage::from_rgb(size, &picture.pixels);
                let options = egui::TextureOptions::LINEAR;
                (
                    picture.number,
                    ui.ctx().load_texture("preview", image, options),
                )
            }
        };
        // The pictures of a video that is played may be drawn smaller.
        let size = self.preview.video().map_or(texture.size_vec2(), |video| {
            Vec2::new(video.width as f32, video.height as f32)
        });
        let size = size / ui.ctx().pixels_per_point();
        let shrink = (space.size() / size).min_elem().min(1.0);
        let at = Rect::from_center_size(space.center(), size * shrink);
        let painter = ui.painter_at(space.expand(2.0));
        let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        painter.image(texture.id(), at, whole, Color32::WHITE);
        let page = self.preview.pages().is_some();
        for mark in self.preview.marks() {
            let corner = at.min + Vec2::new(mark.x, mark.y) * at.size();
            let part = Rect::from_min_size(corner, Vec2::new(mark.width, mark.height) * at.size());
            if page {
                painter.rect_filled(part.expand(1.0), 1.0, WORDS);
            } else {
                for (color, wide) in LINES.into_iter().zip([4.0_f32, 2.0]) {
                    let line = Stroke::new(wide, color);
                    painter.rect_stroke(part.expand(2.0), 2.0, line, StrokeKind::Middle);
                }
            }
        }
        if self.preview.can_play() {
            self.click_to_play(ui, at);
        }
        // Another page, or another size, is on its way.
        if self.preview.loading() {
            let corner = Rect::from_center_size(
                space.center_top() + Vec2::new(0.0, 16.0),
                Vec2::splat(20.0),
            );
            egui::Spinner::new().paint_at(ui, corner);
        }
        self.preview_texture = Some((number, texture));
    }

    /// A click on the picture of a video, or on the cover of music or the
    /// note in its place, plays it, another pauses it. A triangle stands on it while it is not played.
    fn click_to_play(&mut self, ui: &mut egui::Ui, at: Rect) {
        let now = Instant::now();
        let mut playing = self.preview.playing();
        if playing && crate::shell::hidden() {
            self.preview.play(false, now);
            playing = false;
        }
        let response = ui.interact(at, ui.id().with("video"), Sense::click());
        let name = if playing { "Pause" } else { "Play" };
        response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, name));
        if response.clicked() {
            self.preview.play(!playing, now);
        }
        if !playing {
            let c = at.center();
            let painter = ui.painter_at(at);
            painter.circle_filled(c, 24.0, Color32::from_black_alpha(150));
            let triangle = [(-7.0, -11.0), (-7.0, 11.0), (12.0, 0.0)];
            let triangle = triangle.map(|(x, y)| c + Vec2::new(x, y)).to_vec();
            painter.add(egui::Shape::convex_polygon(
                triangle,
                Color32::WHITE,
                Stroke::NONE,
            ));
        }
    }

    /// The place in the video or music, its time, and the volume.
    fn video_controls(&mut self, ui: &mut egui::Ui) {
        if !self.preview.can_play() {
            return;
        }
        let now = Instant::now();
        let length = self.preview.length();
        let at = self.preview.played_at(now).unwrap_or(0);
        // From the bottom up: the time and the volume stand under the bar.
        ui.horizontal(|ui| {
            let playing = self.preview.playing();
            if ui.button(if playing { "Pause" } else { "Play" }).clicked() {
                self.preview.play(!playing, now);
            }
            ui.label(match length {
                0 => format::length(at),
                _ => format!("{} / {}", format::length(at), format::length(length)),
            });
            if self.preview.has_sound() {
                let mut volume = self.preview.volume() * 100.0;
                ui.spacing_mut().slider_width = (ui.available_width() - 60.0).clamp(40.0, 100.0);
                let slider = egui::Slider::new(&mut volume, 0.0..=100.0)
                    .show_value(false)
                    .step_by(1.0);
                if ui.add(slider).on_hover_text("Volume").changed() {
                    self.preview.set_volume(volume / 100.0);
                }
            }
        });
        if length > 0 {
            ui.scope(|ui| {
                ui.spacing_mut().slider_width = (ui.available_width() - 8.0).max(40.0);
                // While it is held, the bar stands where it was put.
                let id = ui.id().with("held");
                let held: Option<u64> = ui.data(|d| d.get_temp(id));
                let mut to = held.unwrap_or(at).min(length);
                let bar = egui::Slider::new(&mut to, 0..=length)
                    .show_value(false)
                    .trailing_fill(true);
                let bar = ui.add(bar);
                if bar.changed() && held != Some(to) {
                    self.preview.go_to_time(to, now);
                }
                ui.data_mut(|d| {
                    if bar.is_pointer_button_down_on() {
                        d.insert_temp(id, to);
                    } else {
                        d.remove::<u64>(id);
                    }
                });
            });
        }
    }

    /// The pages of a PDF, and its matches.
    fn preview_buttons(&mut self, ui: &mut egui::Ui) {
        let Some((page, pages)) = self.preview.pages() else {
            return;
        };
        let (mut to_page, mut to_match) = (None, None);
        let button = |ui: &mut egui::Ui, on: bool, text: &str, says: &str| {
            let button = ui.add_enabled(on, egui::Button::new(text));
            button.on_hover_text(says).clicked()
        };
        // From the bottom up: the matches stand under the pages.
        if self.preview.has_matches() {
            ui.horizontal(|ui| {
                let says = "Goes to the page before this one that holds the text";
                if button(ui, self.preview.has_match(false), "Previous match", says) {
                    to_match = Some(false);
                }
                let says = "Goes to the next page that holds the text";
                if button(ui, self.preview.has_match(true), "Next match", says) {
                    to_match = Some(true);
                }
            });
        }
        ui.horizontal(|ui| {
            if button(ui, page > 0, "<", "Previous page") {
                to_page = page.checked_sub(1);
            }
            ui.label(format!(
                "Page {} of {}",
                format::count(u64::from(page) + 1),
                format::count(u64::from(pages))
            ));
            if button(ui, page + 1 < pages, ">", "Next page") {
                to_page = Some(page + 1);
            }
        });
        if let Some(page) = to_page {
            self.preview.go_to_page(page);
        }
        if let Some(forwards) = to_match {
            self.preview.go_to_match(forwards);
        }
    }
}

/// Stands in for the cover of music without one, in points at most.
const NOTE: f32 = 160.0;

/// Two notes under one beam.
fn note(ui: &egui::Ui, at: Rect) {
    let color = ui.visuals().weak_text_color();
    let painter = ui.painter_at(at);
    let place = |x: f32, y: f32| at.min + Vec2::new(x, y) * at.width();
    let line = Stroke::new(at.width() * 0.05, color);
    for (x, top, bottom) in [(0.36, 0.2, 0.76), (0.8, 0.1, 0.66)] {
        painter.line_segment([place(x, top), place(x, bottom)], line);
        painter.circle_filled(place(x - 0.1, bottom), at.width() * 0.12, color);
    }
    let beam = [(0.335, 0.18), (0.825, 0.07), (0.825, 0.21), (0.335, 0.32)];
    let beam = beam.map(|(x, y)| place(x, y)).to_vec();
    painter.add(egui::Shape::convex_polygon(beam, color, Stroke::NONE));
}

/// The file's name, size, dates and place, and what a video or music says
/// of itself.
fn details(
    ui: &mut egui::Ui,
    subject: &Subject,
    video: Option<VideoFacts>,
    music: Option<&MusicFacts>,
) {
    let row: &ResultRow = &subject.row;
    let line = |ui: &mut egui::Ui, text: RichText| {
        ui.add(egui::Label::new(text).truncate());
    };
    line(ui, RichText::new(&row.name).strong());
    let zone = localtime::Zone::now();
    let date = |t: i64| format::date(t, zone.offset_at(t));
    let mut facts = Vec::new();
    if !row.is_dir {
        facts.push(format::size(row.size));
    }
    for (what, when) in [("Modified", row.modified.0), ("Created", row.created.0)] {
        if when != 0 {
            facts.push(format!("{what} {}", date(when)));
        }
    }
    if let Some(video) = video {
        if video.length > 0 {
            facts.push(format!("Length {}", format::length(video.length)));
        }
        facts.push(format!("{} × {}", video.width, video.height));
    }
    if let Some(music) = music {
        facts.extend(format::music(music));
    }
    for fact in facts {
        line(ui, RichText::new(fact).weak());
    }
    line(ui, RichText::new(&row.folder).weak());
    if let Some(machine) = &subject.machine {
        line(ui, RichText::new(format!("On {machine}")).weak());
    }
}
