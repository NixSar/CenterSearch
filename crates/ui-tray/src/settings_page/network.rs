//! Settings > Network: sharing the search with paired computers, and the
//! computers found on the network.

use core_protocol::message::{
    LastPairing, MAX_PAIRING_CODE, MachineStatus, PEER_ROWS, PEERS_MOST, PeersStatus,
    pairing_code_text,
};
use eframe::egui;
use ui_tray::secret_text::SecretText;
use ui_tray::{model, say};

use super::pick::Pick;
use super::table::Table;
use super::{NETWORK, between, line};
use crate::Window;

const SHARE: &str = "Share search with paired computers";
const MOST: &str = "Maximum paired computers";
const ROWS: &str = "Maximum results per computer";
const THIS: &str = "This computer";
/// The widest a computer's name is shown.
const NAME: f32 = 300.0;

/// "Unlock text search…": the computer it was chosen for, and the password
/// and key file typed for it.
pub(crate) struct TextKeyRow {
    pub(super) machine: String,
    password: SecretText,
    pub(super) key_file: String,
}

impl Window {
    pub(super) fn network(&mut self, ui: &mut egui::Ui) {
        if self.needs_service(ui) {
            return;
        }
        let Some(peers) = self.model.status.as_ref().map(|s| s.peers.clone()) else {
            return;
        };
        ui.add_enabled_ui(self.connected(), |ui| {
            self.group(ui, NETWORK, "Sharing", |s, ui| {
                let mut on = peers.on;
                if s.tick(ui, NETWORK, &mut on, SHARE).changed() {
                    s.asks_at(SHARE);
                    s.model.set_peers_on(on);
                }
                s.refusal(ui, SHARE);
                // On in the settings while the service's part does not run.
                if peers.on && !peers.problem.is_empty() {
                    let why = format!("Sharing could not be started: {}.", peers.problem);
                    say::error(ui, &why);
                }
                if peers.on {
                    s.peer_limits(ui, &peers);
                }
            });
            if !peers.on || peers.name.is_empty() {
                return;
            }
            self.group(ui, NETWORK, THIS, |s, ui| {
                s.this_computer(ui, &peers);
                #[cfg(windows)]
                s.firewall(ui);
            });
            let (paired, others): (Vec<_>, Vec<_>) =
                peers.machines.iter().partition(|m| m.paired);
            self.group(ui, NETWORK, "Paired computers", |s, ui| {
                if paired.is_empty() {
                    ui.label("No computers are paired.");
                    return;
                }
                let columns = ["Computer", "Finds", "Status", "", "", ""];
                let mut table = Table::new(ui, "paired", &columns);
                for m in &paired {
                    s.paired_computer(ui, &mut table, m);
                }
                table.end(ui);
            });
            self.group(ui, NETWORK, "Other computers on your network", |s, ui| {
                if others.is_empty() {
                    ui.label("No other computers were found.");
                    say::explanation(
                        ui,
                        "CenterSearch must be running on the other computer, with sharing turned on.",
                    );
                }
                for (i, m) in others.iter().enumerate() {
                    if i > 0 {
                        between(ui);
                    }
                    s.other_computer(ui, m);
                }
            });
        });
    }

    /// How many computers may be paired and how many results each gives.
    fn peer_limits(&mut self, ui: &mut egui::Ui, peers: &PeersStatus) {
        let now = (peers.most, peers.rows);
        // Kept here while it is dragged or typed, sent once that is over.
        let (mut most, mut rows) = self.limit_edits.unwrap_or(now);
        let number = |s: &mut Self, ui: &mut egui::Ui, label, v: &mut u32, range| {
            let r = s.row(ui, NETWORK, label, |_, ui| {
                ui.add(egui::DragValue::new(v).range(range))
            });
            r.dragged() || r.has_focus()
        };
        let mut edited = number(self, ui, MOST, &mut most, PEERS_MOST);
        edited |= number(self, ui, ROWS, &mut rows, PEER_ROWS);
        if edited {
            self.limit_edits = Some((most, rows));
            return;
        }
        self.limit_edits = None;
        if (most, rows) != now {
            self.asks_at(ROWS);
            self.model.set_peer_limits(most, rows);
        }
        self.refusal(ui, ROWS);
    }

    /// Windows' firewall keeps paired computers out until they are allowed.
    #[cfg(windows)]
    fn firewall(&mut self, ui: &mut egui::Ui) {
        use ui_tray::appearance::State;
        use ui_tray::installed::Firewall;
        let wake = |ui: &egui::Ui| {
            let ctx = ui.ctx().clone();
            move || ctx.request_repaint()
        };
        self.firewall.look(wake(ui));
        let Firewall::Told(answer) = &self.firewall else {
            return;
        };
        let why = match answer {
            Ok(true) => return,
            Ok(false) => None,
            Err(why) => Some(why.clone()),
        };
        between(ui);
        let allow = line(ui, |ui| {
            ui.strong("Windows Firewall");
            if why.is_none() {
                say::status(ui, State::Warning, "Blocks paired computers");
            }
            self.button(ui, NETWORK, "Allow in Windows Firewall")
                .clicked()
        });
        if let Some(why) = why {
            say::error(ui, &why);
        }
        if allow {
            self.firewall.allow(wake(ui));
        }
    }

    /// This computer's name and its pairing code.
    fn this_computer(&mut self, ui: &mut egui::Ui, peers: &PeersStatus) {
        line(ui, |ui| {
            ui.strong(&peers.name);
            if self.button(ui, NETWORK, "Show pairing code").clicked() {
                self.asks_at(THIS);
                self.model.show_pairing_code();
            }
            if !peers.code.is_empty() {
                ui.label(
                    egui::RichText::new(pairing_code_text(&peers.code))
                        .monospace()
                        .strong(),
                );
            }
        });
        if peers.code.is_empty() {
            say::explanation(
                ui,
                "Type the code on the other computer to pair it with this one.",
            );
        } else {
            say::explanation(
                ui,
                &format!(
                    "Type this code on the other computer within {}.",
                    model::code_time_text(peers.code_seconds)
                ),
            );
        }
        match &peers.last_pairing {
            LastPairing::None => {}
            LastPairing::Paired { machine } => {
                ui.label(format!("Paired with {machine}."));
            }
            LastPairing::NoMatch => {
                say::error(ui, model::no_match_text(!peers.code.is_empty()));
            }
            LastPairing::NameTaken { machine } => {
                say::error(
                    ui,
                    &format!(
                        "A computer named {machine} is already paired. Unpair it, then pair again."
                    ),
                );
            }
            LastPairing::Full { machine } => {
                say::error(
                    ui,
                    &format!("{machine} was not paired: pairing limit reached."),
                );
            }
        }
        self.refusal(ui, THIS);
    }

    fn paired_computer(&mut self, ui: &mut egui::Ui, table: &mut Table, m: &MachineStatus) {
        table.row(ui, |row, ui| {
            let r = row.text(ui, egui::RichText::new(&m.name).strong(), NAME);
            self.mark(ui, NETWORK, &m.name, &r);
            row.cell(ui, |ui| ui.weak(model::machine_finds_text(m)));
            row.cell(ui, |ui| {
                let (state, text) = model::machine_state(m.state);
                say::status(ui, state, text);
            });
            row.cell(ui, |ui| {
                let mut search = m.on;
                let label = "Include in search";
                if self.tick(ui, NETWORK, &mut search, label).changed() {
                    self.asks_at(&m.name);
                    self.model.set_machine_on(&m.name, search);
                }
            });
            row.cell(ui, |ui| {
                let mut files = m.files;
                let label = "Allow opening and copying files";
                if self.tick(ui, NETWORK, &mut files, label).changed() {
                    self.asks_at(&m.name);
                    self.model.set_machine_files(&m.name, files);
                }
            });
            row.cell(ui, |ui| {
                if !m.text && self.button(ui, NETWORK, "Unlock text search…").clicked() {
                    self.text_key = Some(TextKeyRow {
                        machine: m.name.clone(),
                        password: SecretText::default(),
                        key_file: String::new(),
                    });
                }
                if self.button(ui, NETWORK, "Unpair").clicked() {
                    self.asks_at(&m.name);
                    self.model.unpair(&m.name);
                }
            });
        });
        if let Some(why) = model::machine_state_why(m.state) {
            say::explanation(ui, why);
        }
        let open = self.text_key.as_ref().is_some_and(|r| r.machine == m.name);
        if open && m.text {
            self.text_key = None;
        } else if open {
            self.text_key_row(ui);
        }
        self.refusal(ui, &m.name);
    }

    /// Below a computer "Unlock text search…" was chosen for: its password,
    /// its key file, Unlock and Cancel.
    fn text_key_row(&mut self, ui: &mut egui::Ui) {
        let Some(row) = &mut self.text_key else {
            return;
        };
        say::explanation(
            ui,
            &format!(
                "Enter the password, key file, or both that {} uses for its stored text.",
                row.machine
            ),
        );
        let mut browse = false;
        egui::Grid::new("text-key")
            .spacing([16.0, 6.0])
            .show(ui, |ui| {
                ui.label("Password");
                row.password.show(ui, 180.0);
                ui.end_row();
                ui.label("Key file");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut row.key_file)
                            .hint_text("a copy of its key file")
                            .desired_width(240.0),
                    );
                    browse = ui.button("Browse…").clicked();
                });
                ui.end_row();
            });
        let (mut send, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            let filled = !row.password.is_empty() || !row.key_file.is_empty();
            send = ui
                .add_enabled(filled, egui::Button::new("Unlock"))
                .clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if send {
            self.asked_at.clone_from(&row.machine);
            self.model
                .send_text_key(&row.machine, row.password.text(), &row.key_file);
            row.password.wipe();
        }
        if browse {
            let machine = row.machine.clone();
            self.pick(ui.ctx(), Pick::TheirKeyFile(machine));
        }
        if cancel {
            self.text_key = None;
        }
    }

    /// A computer that is not paired, with "Pair…" and the row for the code
    /// it shows; one that cannot be paired, with its state.
    fn other_computer(&mut self, ui: &mut egui::Ui, m: &MachineStatus) {
        let why_not = model::machine_state_why(m.state);
        line(ui, |ui| {
            let r = ui.strong(&m.name);
            self.mark(ui, NETWORK, &m.name, &r);
            if why_not.is_some() {
                let (state, text) = model::machine_state(m.state);
                say::status(ui, state, text);
            } else if self.button(ui, NETWORK, "Pair…").clicked() {
                self.pair_open = Some(m.name.clone());
                self.pair_code.clear();
                self.model.pair_message = None;
            }
        });
        if let Some(why) = why_not {
            say::explanation(ui, why);
            return;
        }
        if self.pair_open.as_deref() != Some(m.name.as_str()) {
            return;
        }
        line(ui, |ui| {
            ui.label("Pairing code");
            let typed = ui.add(
                egui::TextEdit::singleline(&mut self.pair_code)
                    .hint_text("1234-5678")
                    .char_limit(MAX_PAIRING_CODE)
                    .desired_width(90.0),
            );
            let entered = typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let waits = self.model.pairing_waits();
            let pair = ui.add_enabled(!waits, egui::Button::new("Pair"));
            if (pair.clicked() || entered) && !waits {
                self.model.pair_with(&m.name, &self.pair_code);
            }
            if ui.button("Cancel").clicked() {
                self.pair_open = None;
                self.model.pair_message = None;
            }
            if waits {
                ui.label("Pairing…");
            }
        });
        say::explanation(
            ui,
            &format!(
                "Open Settings > Network on {} and select Show pairing code.",
                m.name
            ),
        );
        if let Some(e) = &self.model.pair_message {
            say::error(ui, e);
        }
    }
}
