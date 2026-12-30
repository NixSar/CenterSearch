//! The table of the paired computers' results, below the local ones. What
//! it holds is decided in [`ui_tray::peer_table`].

use eframe::egui::{self, Rect, Sense, Vec2};
use ui_tray::copying::Item;
use ui_tray::model::full_path;
use ui_tray::peer_table::KEYS;
use ui_tray::{columns, rows::Places};

use crate::{RowAction, Window, table};

impl Window {
    /// The table in a panel of its own; nothing while no paired computer
    /// gave a row.
    pub(crate) fn peer_table(&mut self, ui: &mut egui::Ui) {
        if self.model.peers.is_empty() {
            return;
        }
        egui::Panel::bottom("peer-rows")
            .resizable(true)
            .default_size(ui.available_height() / 3.0)
            .show_inside(ui, |ui| self.peer_rows(ui));
    }

    fn peer_rows(&mut self, ui: &mut egui::Ui) {
        ui.weak(self.model.peers.title());
        let look = table::Look::of(ui);
        self.peer_headings(ui, &look);
        ui.separator();
        let edges = columns::edges(&self.peer_widths, look.width);
        let mut action = None;
        let mut picked = false;
        let area = table::scroll_area(ui).id_salt("peer-list");
        area.show_viewport(ui, |ui, viewport| {
            let peers = &self.model.peers;
            let places = Places::new(&peers.tall, peers.len(), look.step(), look.line);
            ui.set_height((places.top(u32::MAX) as f32 - look.space).max(0.0));
            let seen = places.seen(viewport.min.y, viewport.max.y);
            let heights: Vec<f32> = seen
                .clone()
                .map(|i| places.height(i) - look.space)
                .collect();
            let list = ui.max_rect();
            let y = |row| (f64::from(list.top()) + places.top(row)) as f32;
            let rect = Rect::from_x_y_ranges(list.x_range(), y(seen.start)..=y(seen.end));
            let ui = &mut ui.new_child(egui::UiBuilder::new().max_rect(rect));
            // A row keeps its id wherever the list is scrolled to.
            ui.skip_ahead_auto_ids(seen.start as usize);
            let zone = localtime::Zone::now();
            for (i, height) in seen.zip(heights) {
                let (rect, response) =
                    ui.allocate_exact_size(Vec2::new(look.width, height), Sense::CLICK);
                let peers = &mut self.model.peers;
                let selected = peers.selection.contains(i);
                table::fill(ui, rect, selected, response.hovered());
                let Some((machine, row)) = peers.get(i) else {
                    continue;
                };
                let cells = table::cells(row, &zone);
                let cells = cells.iter().map(String::as_str).chain([machine]);
                let line = row.line.as_ref();
                table::texts(ui, &look, &edges, rect, cells, line, selected);
                if response.clicked() {
                    let held = ui.input(|i| i.modifiers);
                    if held.shift {
                        peers.selection.shift_click(i);
                    } else if held.command {
                        peers.selection.ctrl_click(i);
                    } else {
                        peers.selection.click(i);
                    }
                    picked = true;
                }
                if response.double_clicked() {
                    let selected = self.model.peers.selected();
                    match self.not_opened(&selected) {
                        Some(why) => self.open_error = Some(why.to_owned()),
                        None => {
                            action = selected
                                .first()
                                .map(|(machine, r)| RowAction::PeerOpen(Item::of(machine, r)));
                        }
                    }
                }
                let peers = &mut self.model.peers;
                if response.secondary_clicked() {
                    peers.selection.right_click(i);
                    picked = true;
                }
                response.context_menu(|ui| {
                    if let Some(a) = self.peer_menu(ui) {
                        action = Some(a);
                    }
                });
            }
        });
        if picked {
            // One list has the selection, and with it the preview.
            self.selection.clear();
            self.follow.forget();
        }
        if let Some(a) = action {
            self.do_row(ui.ctx(), a);
        }
    }

    fn peer_headings(&mut self, ui: &mut egui::Ui, look: &table::Look) {
        let peers = &self.model.peers;
        let by = KEYS.iter().position(|k| *k == peers.by());
        let sorted = by.map(|i| (i, peers.descending()));
        let edges = columns::edges(&self.peer_widths, look.width);
        let used = table::headings(ui, look, &columns::PEER_HEADINGS, &edges, sorted);
        if let Some(i) = used.clicked {
            // Again on the same column reverses it.
            let descending = sorted.is_some_and(|(column, down)| column == i && !down);
            self.model.sort_peers(KEYS[i], descending);
        }
        if let Some((edge, by)) = used.dragged {
            self.peer_widths = columns::resize(self.peer_widths, edge, by);
        }
    }

    /// The right-click menu for the selected rows; the entry chosen, if any.
    fn peer_menu(&self, ui: &mut egui::Ui) -> Option<RowAction> {
        let selected = self.model.peers.selected();
        let lines = |texts: Vec<String>| Some(RowAction::Copy(texts.join("\n")));
        let mut chosen = None;
        let entry = |ui: &mut egui::Ui, label: &str, refused: Option<&str>| {
            let button = ui.add_enabled(refused.is_none(), egui::Button::new(label));
            match refused {
                Some(why) => button.on_disabled_hover_text(why).clicked(),
                None => button.clicked(),
            }
        };
        if entry(ui, "Open", self.not_opened(&selected)) {
            chosen = selected
                .first()
                .map(|(machine, r)| RowAction::PeerOpen(Item::of(machine, r)));
        }
        if entry(ui, "Copy to folder…", self.none_copied(&selected)) {
            let items = selected.iter().map(|(machine, r)| Item::of(machine, r));
            chosen = Some(RowAction::PeerCopy(items.collect()));
        }
        ui.separator();
        if ui.button("Copy name").clicked() {
            chosen = lines(selected.iter().map(|(_, r)| r.name.clone()).collect());
        }
        if ui.button("Copy full path").clicked() {
            chosen = lines(selected.iter().map(|(_, r)| full_path(r)).collect());
        }
        chosen
    }
}
