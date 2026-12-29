//! Settings > Plugins, in the order things are done: encryption, the
//! plugins with their settings, and the stored text.

use core_protocol::images::{ImagesStatus, MIN_PASSWORD, Protection};
use core_protocol::message::{
    PluginKind, PluginSetting, PluginStatus, SettingKind, SettingValue, Status,
};
use eframe::egui;
use ui_tray::appearance::State;
use ui_tray::secret_text::SecretText;
use ui_tray::{model, say};

use super::pick::Pick;
use super::{NAME_WIDTH, PLUGINS, between, gap, line};
use crate::Window;

const ENCRYPTION: &str = "Encryption";
const STORED: &str = "Stored text";
/// The width of a password box.
const BOX: f32 = 180.0;
/// The size of a dropdown with its name above it.
const CHOICE: egui::Vec2 = egui::vec2(160.0, 48.0);

/// Whether a setting is a dropdown without a description. Those that follow
/// one another stand side by side.
fn bare_choice(s: &PluginSetting) -> bool {
    matches!(s.kind, SettingKind::Choice { .. }) && say::label_and_explanation(&s.label).1.is_none()
}

/// What the page keeps between frames.
#[derive(Default)]
pub(crate) struct PluginsPage {
    /// The rows of "Set up…" or "Change…" are open.
    change_open: bool,
    /// The plugin whose tick opened them: it is enabled once encryption is
    /// set up.
    enabling: Option<String>,
    use_password: bool,
    use_key_file: bool,
    password: SecretText,
    password_again: SecretText,
    old_password: SecretText,
    key_file: String,
    /// The row of "Unlock…" is open.
    unlock_open: bool,
    unlock_password: SecretText,
    /// "Ask for the password…" was cleared: the row for the password to
    /// keep is open.
    keep_open: bool,
    keep_password: SecretText,
    confirm_delete: bool,
    /// What the rows could not do, such as passwords that differ.
    problem: Option<String>,
}

impl PluginsPage {
    fn forget_typed(&mut self) {
        self.password.wipe();
        self.password_again.wipe();
        self.old_password.wipe();
        self.unlock_password.wipe();
        self.keep_password.wipe();
    }

    /// Opens the rows of the encryption, as `images` has it now.
    fn open_rows(&mut self, images: &ImagesStatus) {
        let kind = images.protection;
        self.forget_typed();
        self.change_open = true;
        self.unlock_open = false;
        self.use_password = kind.has_password() || kind == Protection::None;
        self.use_key_file = kind.has_key_file();
        self.key_file = images.key_file.clone();
        self.problem = None;
    }

    fn close_rows(&mut self) {
        self.forget_typed();
        self.change_open = false;
        self.problem = None;
    }

    /// The tick of a plugin that stores text, before encryption is set up:
    /// on asks for the encryption, off takes that back.
    fn ticked(&mut self, plugin: &str, on: bool, images: &ImagesStatus) {
        if on {
            self.open_rows(images);
            self.enabling = Some(plugin.to_owned());
        } else {
            self.close_rows();
            self.enabling = None;
        }
    }

    /// Whether `plugin` waits for the encryption asked for with its tick.
    fn waits(&self, plugin: &str) -> bool {
        self.enabling.as_deref() == Some(plugin)
    }

    /// Whether to enable `plugin` now: it was ticked and encryption is set
    /// up. When that was refused, the plugin waits no longer.
    fn enable_now(&mut self, plugin: &str, images: &ImagesStatus, refused: bool) -> bool {
        if !self.waits(plugin) || self.change_open {
            return false;
        }
        let ready = images.protection != Protection::None && !images.locked;
        if ready || refused {
            self.enabling = None;
        }
        ready
    }

    /// "Browse…" of the open rows.
    pub(super) fn key_file_chosen(&mut self, path: String) {
        if self.change_open {
            self.key_file = path;
        }
    }

    /// "Create…" of the open rows: writes the new key file there.
    pub(super) fn key_file_made(&mut self, path: &std::path::Path) {
        if !self.change_open {
            return;
        }
        match make_key_file(path) {
            Ok(()) => {
                self.key_file = path.display().to_string();
                self.problem = None;
            }
            Err(e) => self.problem = Some(format!("The key file could not be saved: {e}.")),
        }
    }

    /// What is missing before the rows can be applied.
    /// `now`: the encryption in use.
    fn missing(&self, now: Protection, kind: Protection) -> Option<String> {
        let what = if now.has_password() && self.old_password.is_empty() {
            "Enter the current password."
        } else if kind == Protection::None {
            "Select a password, a key file, or both."
        } else if kind.has_password() && self.password.is_empty() {
            "Enter a password."
        } else if kind.has_password() && self.password.text().chars().count() < MIN_PASSWORD {
            return Some(format!(
                "A password needs at least {MIN_PASSWORD} characters."
            ));
        } else if kind.has_password() && self.password.text() != self.password_again.text() {
            "The passwords do not match."
        } else if kind.has_key_file() && self.key_file.is_empty() {
            "Choose or create a key file."
        } else {
            return None;
        };
        Some(what.to_owned())
    }
}

/// Writes a new key file: 32 random bytes. Never in the place of a file
/// that is there: it may be the key in use. On Linux only the user may
/// read it.
fn make_key_file(path: &std::path::Path) -> Result<(), String> {
    use std::io::Write;
    let key = media_db::crypt::random_key().map_err(|e| e.to_string())?;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => {
            "a file with this name exists and may be a key in use. Choose another name".to_owned()
        }
        _ => e.to_string(),
    })?;
    file.write_all(key.as_slice())
        .and_then(|()| file.sync_all())
        .map_err(|e| {
            drop(file);
            let _ = std::fs::remove_file(path);
            e.to_string()
        })
}

impl Window {
    pub(super) fn plugins(&mut self, ui: &mut egui::Ui) {
        if self.needs_service(ui) {
            return;
        }
        let Some(status) = self.model.status.clone() else {
            return;
        };
        ui.add_enabled_ui(self.connected(), |ui| {
            self.group(ui, PLUGINS, ENCRYPTION, |s, ui| {
                s.encryption(ui, &status.images);
            });
            self.group(ui, PLUGINS, "Installed plugins", |s, ui| {
                if status.plugins.is_empty() {
                    ui.label("No plugins are installed.");
                    say::explanation(
                        ui,
                        "Copy a plugin's .csplugin file to the plugins folder next to the \
                         program to install it.",
                    );
                }
                for (i, p) in status.plugins.iter().enumerate() {
                    if i > 0 {
                        between(ui);
                    }
                    s.plugin_rows(ui, &status, p);
                }
            });
            self.group(ui, PLUGINS, STORED, |s, ui| {
                s.stored_text(ui, &status.images);
            });
        });
    }

    /// One plugin: its tick with its name and version, what it does, what it
    /// is doing or why it is disabled, and its options.
    fn plugin_rows(&mut self, ui: &mut egui::Ui, status: &Status, p: &PluginStatus) {
        // A plugin that works on files stores their text: encryption first.
        let stores = p.kind == PluginKind::Worker;
        let not_yet = !p.on && stores && status.images.protection == Protection::None;
        let refused = self.asked_at == p.folder && self.model.message.is_some();
        if self
            .plugins_page
            .enable_now(&p.folder, &status.images, refused)
        {
            self.asks_at(&p.folder);
            self.model.set_plugin_on(&p.folder, true);
        }
        let label = if p.version.is_empty() {
            p.name.clone()
        } else {
            format!("{} {}", p.name, p.version)
        };
        let mut on = p.on || self.plugins_page.waits(&p.folder);
        let r = ui.checkbox(&mut on, egui::RichText::new(&label).size(16.0).strong());
        self.mark(ui, PLUGINS, &label, &r);
        if r.changed() {
            if not_yet {
                self.plugins_page.ticked(&p.folder, on, &status.images);
            } else {
                self.asks_at(&p.folder);
                self.model.set_plugin_on(&p.folder, on);
            }
        }
        let indent = say::tick_indent(ui);
        say::indented(ui, indent, |ui| self.plugin_body(ui, status, p));
    }

    /// What stands under a plugin's name.
    fn plugin_body(&mut self, ui: &mut egui::Ui, status: &Status, p: &PluginStatus) {
        if !p.description.is_empty() {
            say::explanation(ui, &p.description);
        }
        if let Some(line) = model::plugin_line(p) {
            ui.add_space(5.0);
            say::status(ui, line.state, &line.text);
            ui.add_space(2.0);
        }
        self.refusal(ui, &p.folder);
        if self.plugins_page.change_open && self.plugins_page.waits(&p.folder) {
            ui.label(
                "The text it reads is stored encrypted. Choose a password, a key file, or both.",
            );
            self.change_rows(ui, &status.images);
            if let Some(problem) = &self.plugins_page.problem {
                say::error(ui, problem);
            }
        }
        if !p.network_enforced {
            gap(ui);
            say::warning(
                ui,
                "This plugin can reach any network. Enable it only if you trust it.",
            );
        }
        let mut rest = p.settings.as_slice();
        // Under a tick they stand below its text.
        let mut indent = 0.0;
        while let Some(first) = rest.first() {
            gap(ui);
            let bare = rest.iter().take_while(|s| bare_choice(s)).count();
            if bare > 1 {
                say::indented(ui, indent, |ui| self.choices(ui, &p.folder, &rest[..bare]));
                rest = &rest[bare..];
            } else {
                self.plugin_setting(ui, &p.folder, first);
                let tick = matches!(first.kind, SettingKind::Bool);
                indent = if tick { say::tick_indent(ui) } else { 0.0 };
                rest = &rest[1..];
            }
        }
    }

    /// The name of an option of a plugin and its value, which stands where
    /// the values of the page do.
    fn option<T>(
        &mut self,
        ui: &mut egui::Ui,
        label: &str,
        value: impl FnOnce(&mut Self, &mut egui::Ui) -> T,
    ) -> T {
        let at = NAME_WIDTH - say::tick_indent(ui);
        self.row_at(ui, at, PLUGINS, label, value)
    }

    /// Dropdowns side by side, each under its name.
    fn choices(&mut self, ui: &mut egui::Ui, folder: &str, settings: &[PluginSetting]) {
        ui.horizontal_wrapped(|ui| {
            for s in settings {
                let down = egui::Layout::top_down(egui::Align::Min);
                let new = ui
                    .allocate_ui_with_layout(CHOICE, down, |ui| {
                        ui.set_min_size(CHOICE);
                        self.name(ui, PLUGINS, &s.label);
                        ui.spacing_mut().combo_width = 130.0;
                        self.setting_widget(ui, folder, s)
                    })
                    .inner;
                if let Some(value) = new {
                    self.asks_at(folder);
                    self.model.set_plugin_setting(folder, &s.key, value);
                }
            }
        });
    }

    /// One plugin setting: a checkbox carries its own label, anything else
    /// stands behind it.
    fn plugin_setting(&mut self, ui: &mut egui::Ui, folder: &str, s: &PluginSetting) {
        let (label, explanation) = say::label_and_explanation(&s.label);
        let is_tick = matches!(
            (&s.kind, &s.value),
            (SettingKind::Bool, SettingValue::Bool(_))
        );
        let new = if let (SettingKind::Bool, SettingValue::Bool(on)) = (&s.kind, &s.value) {
            let mut on = *on;
            self.tick(ui, PLUGINS, &mut on, label)
                .changed()
                .then_some(SettingValue::Bool(on))
        } else {
            self.option(ui, label, |page, ui| page.setting_widget(ui, folder, s))
        };
        match explanation {
            Some(text) if is_tick => {
                say::tick_explanation(ui, text);
            }
            Some(text) => {
                say::explanation(ui, text);
            }
            None => {}
        }
        if let Some(value) = new {
            self.asks_at(folder);
            self.model.set_plugin_setting(folder, &s.key, value);
        }
    }

    /// The stored text: what it waits for, and its two buttons.
    fn stored_text(&mut self, ui: &mut egui::Ui, images: &ImagesStatus) {
        for notice in &images.notices {
            say::warning(ui, notice);
        }
        if !images.notices.is_empty() {
            gap(ui);
        }
        if self.button(ui, PLUGINS, "Retry failed files").clicked() {
            self.asks_at(STORED);
            self.model.retry_work();
        }
        gap(ui);
        if self.button(ui, PLUGINS, "Delete stored text…").clicked() {
            self.plugins_page.confirm_delete = true;
        }
        say::explanation(
            ui,
            "Deletes all text indexed from your files. The files themselves are not changed.",
        );
        self.refusal(ui, STORED);
    }

    /// How the stored text is encrypted, with "Set up…" or "Change…",
    /// "Lock now" and "Unlock…".
    fn encryption(&mut self, ui: &mut egui::Ui, images: &ImagesStatus) {
        let kind = images.protection;
        line(ui, |ui| {
            if kind == Protection::None {
                ui.label(model::protection_text(kind));
            } else {
                ui.strong(model::protection_text(kind));
                if images.locked {
                    say::status(ui, State::Warning, "Locked");
                } else {
                    say::status(ui, State::Fine, "Unlocked");
                }
            }
            let change = if kind == Protection::None {
                "Set up…"
            } else {
                "Change…"
            };
            if self.button(ui, PLUGINS, change).clicked() {
                let page = &mut self.plugins_page;
                let open = page.change_open && page.enabling.is_none();
                page.enabling = None;
                if open {
                    page.close_rows();
                } else {
                    page.open_rows(images);
                }
            }
            if kind.has_password()
                && !images.locked
                && self.button(ui, PLUGINS, "Lock now").clicked()
            {
                self.asks_at(ENCRYPTION);
                self.model.lock_images();
            }
            if kind.has_password() && images.locked && self.button(ui, PLUGINS, "Unlock…").clicked()
            {
                let page = &mut self.plugins_page;
                page.forget_typed();
                page.unlock_open = !page.unlock_open;
                page.change_open = false;
            }
        });
        if kind.has_key_file() {
            ui.label(format!("Key file: {}", images.key_file));
        }
        say::explanation(
            ui,
            "Encrypts all text indexed from your files. Opening it requires the password, the key \
             file, or both.",
        );
        if !images.locked {
            self.plugins_page.unlock_open = false;
        }
        if self.plugins_page.unlock_open {
            line(ui, |ui| {
                ui.label("Password");
                let page = &mut self.plugins_page;
                let typed = page.unlock_password.show(ui, BOX);
                let entered = typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let filled = !page.unlock_password.is_empty();
                let unlock = ui.add_enabled(filled, egui::Button::new("Unlock"));
                if filled && (unlock.clicked() || entered) {
                    self.model.unlock_images(page.unlock_password.text());
                    page.forget_typed();
                    self.asks_at(ENCRYPTION);
                }
            });
        }
        if kind.has_password() {
            gap(ui);
            self.ask_password(ui, images);
        }
        if self.plugins_page.enabling.is_none() {
            if self.plugins_page.change_open {
                self.change_rows(ui, images);
            }
            if let Some(problem) = &self.plugins_page.problem {
                say::error(ui, problem);
            }
        }
        self.refusal(ui, ENCRYPTION);
    }

    /// "Ask for the password every time the service starts", and the
    /// password to keep once it is cleared.
    fn ask_password(&mut self, ui: &mut egui::Ui, images: &ImagesStatus) {
        const ASK: &str = "Ask for the password every time the service starts";
        // Without a key store there is nowhere to keep it.
        let mut ask = images.ask_password || !images.can_keep_password;
        let page = &mut self.plugins_page;
        page.keep_open &= images.ask_password && images.can_keep_password;
        ask &= !page.keep_open;
        let r = ui.add_enabled(images.can_keep_password, egui::Checkbox::new(&mut ask, ASK));
        let changed = r.changed();
        self.mark(ui, PLUGINS, ASK, &r);
        say::tick_explanation(
            ui,
            if images.can_keep_password {
                "The password is not saved. Text search stays locked until you enter it every time."
            } else {
                "Cannot be turned off, because this computer has no key store to save the \
                 password in. Text search stays locked until you enter it every time."
            },
        );
        let page = &mut self.plugins_page;
        if changed {
            page.keep_password.wipe();
            page.keep_open = !ask;
            if ask && !images.ask_password {
                self.asks_at(ENCRYPTION);
                self.model.set_ask_password(true, "");
            }
        }
        let page = &mut self.plugins_page;
        if !page.keep_open {
            return;
        }
        let mut keep = false;
        line(ui, |ui| {
            ui.label("Password");
            let typed = page.keep_password.show(ui, BOX);
            let entered = typed.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let filled = !page.keep_password.is_empty();
            let save = ui.add_enabled(filled, egui::Button::new("Save"));
            keep = filled && (save.clicked() || entered);
            if ui.button("Cancel").clicked() {
                page.keep_password.wipe();
                page.keep_open = false;
            }
        });
        if keep {
            self.model
                .set_ask_password(false, page.keep_password.text());
            page.keep_password.wipe();
            self.asks_at(ENCRYPTION);
        }
    }

    /// The rows "Set up…", "Change…" and the tick of a plugin that stores
    /// text open.
    fn change_rows(&mut self, ui: &mut egui::Ui, images: &ImagesStatus) {
        gap(ui);
        let mut pick = None;
        let page = &mut self.plugins_page;
        if images.protection.has_password() {
            line(ui, |ui| {
                ui.label("Current password");
                page.old_password.show(ui, BOX);
            });
        }
        ui.checkbox(&mut page.use_password, "Password");
        if page.use_password {
            ui.indent("encryption-password", |ui| {
                egui::Grid::new("plugins-password")
                    .spacing([16.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("New password");
                        page.password.show(ui, BOX);
                        if !page.password.is_empty() {
                            ui.label(model::password_strength(page.password.text()));
                        }
                        ui.end_row();
                        ui.label("Confirm password");
                        page.password_again.show(ui, BOX);
                        ui.end_row();
                    });
            });
        }
        ui.checkbox(&mut page.use_key_file, "Key file");
        if page.use_key_file {
            ui.indent("encryption-key-file", |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut page.key_file)
                            .hint_text("path of the key file")
                            .desired_width(260.0),
                    );
                    if ui.button("Browse…").clicked() {
                        pick = Some(Pick::KeyFile);
                    }
                    if ui.button("Create…").clicked() {
                        pick = Some(Pick::NewKeyFile);
                    }
                });
            });
        }
        say::danger(
            ui,
            "WARNING! Without the password or key file the stored text cannot be opened. Keep a \
             copy of the key file.",
        );
        let (mut save, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            let name = if page.enabling.is_some() {
                "Save and enable"
            } else {
                "Save"
            };
            save = ui.button(name).clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if save {
            let kind = model::protection_kind(page.use_password, page.use_key_file);
            page.problem = page.missing(images.protection, kind);
            if page.problem.is_none() {
                let key_file = if kind.has_key_file() {
                    page.key_file.as_str()
                } else {
                    ""
                };
                let password = if kind.has_password() {
                    page.password.text()
                } else {
                    ""
                };
                self.model
                    .set_image_protection(kind, password, key_file, page.old_password.text());
                page.forget_typed();
                page.change_open = false;
                let at = page.enabling.clone();
                self.asks_at(at.unwrap_or_else(|| ENCRYPTION.to_owned()));
            }
        } else if cancel {
            page.close_rows();
            page.enabling = None;
        }
        if let Some(what) = pick {
            self.pick(ui.ctx(), what);
        }
    }

    /// The questions of the page, above it.
    pub(super) fn plugins_questions(&mut self, ctx: &egui::Context) {
        if !self.plugins_page.confirm_delete {
            return;
        }
        let question = "All text indexed from your files is deleted.";
        if let Some(yes) = super::ask(ctx, "Delete stored text", question, "Delete") {
            self.plugins_page.confirm_delete = false;
            if yes {
                self.asks_at(STORED);
                self.model.delete_image_data();
            }
        }
    }

    /// One plugin setting; the new value when the user changed it.
    fn setting_widget(
        &mut self,
        ui: &mut egui::Ui,
        folder: &str,
        s: &PluginSetting,
    ) -> Option<SettingValue> {
        match (&s.kind, &s.value) {
            (SettingKind::Bool, SettingValue::Bool(b)) => {
                let mut v = *b;
                ui.checkbox(&mut v, "")
                    .changed()
                    .then_some(SettingValue::Bool(v))
            }
            (SettingKind::Int { min, max }, SettingValue::Int(n)) => {
                // Kept here while it is dragged or typed, sent once that is
                // over.
                let key = (folder.to_owned(), s.key.clone());
                let mut v = match self.plugin_edits.get(&key) {
                    Some(SettingValue::Int(e)) => *e,
                    _ => *n,
                };
                let r = ui.add(egui::DragValue::new(&mut v).range(*min..=*max));
                if r.dragged() || r.has_focus() {
                    self.plugin_edits.insert(key, SettingValue::Int(v));
                    return None;
                }
                self.plugin_edits.remove(&key);
                (v != *n).then_some(SettingValue::Int(v))
            }
            (SettingKind::Choice { choices }, SettingValue::Text(t)) => {
                let mut v = t.clone();
                egui::ComboBox::from_id_salt(("plugin-choice", folder, &s.key))
                    .selected_text(v.clone())
                    .show_ui(ui, |ui| {
                        for c in choices {
                            ui.selectable_value(&mut v, c.clone(), c);
                        }
                    });
                (v != *t).then_some(SettingValue::Text(v))
            }
            (SettingKind::Text, SettingValue::Text(t)) => {
                // Kept here while it is typed, sent once the box is left.
                let key = (folder.to_owned(), s.key.clone());
                let mut v = match self.plugin_edits.get(&key) {
                    Some(SettingValue::Text(e)) => e.clone(),
                    _ => t.clone(),
                };
                let r = ui.add(egui::TextEdit::singleline(&mut v).desired_width(240.0));
                if r.has_focus() {
                    self.plugin_edits.insert(key, SettingValue::Text(v));
                    return None;
                }
                self.plugin_edits.remove(&key);
                (v != *t).then_some(SettingValue::Text(v))
            }
            _ => {
                ui.weak("(This setting needs a newer version of CenterSearch.)");
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_dropdowns_without_a_description_stand_side_by_side() {
        let setting = |label: &str, kind| PluginSetting {
            key: "a".into(),
            label: label.into(),
            kind,
            value: SettingValue::Text("Detect".into()),
        };
        let choice = || SettingKind::Choice {
            choices: vec!["Detect".into()],
        };
        assert!(bare_choice(&setting("Latin", choice())));
        assert!(!bare_choice(&setting("Latin (Letters.)", choice())));
        assert!(!bare_choice(&setting("Latin", SettingKind::Text)));
    }

    #[test]
    fn a_key_file_never_replaces_a_file() {
        let base = test_folders::small();
        let dir = base.join("unit").join("ui-tray").join("key-file");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("a.key");
        make_key_file(&path).unwrap();
        let key = std::fs::read(&path).unwrap();
        assert_eq!(key.len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let why = make_key_file(&path).unwrap_err();
        assert!(why.contains("exists"), "{why}");
        assert_eq!(std::fs::read(&path).unwrap(), key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tick_asks_for_encryption_and_then_enables_its_plugin() {
        let mut images = ImagesStatus::default();
        let mut page = PluginsPage::default();
        page.ticked("ocr", true, &images);
        assert!(page.change_open && page.use_password && page.waits("ocr"));
        assert!(!page.enable_now("ocr", &images, false), "rows still open");
        // Saved: it waits for the service, then the plugin is enabled once.
        page.change_open = false;
        assert!(!page.enable_now("ocr", &images, false));
        images.protection = Protection::Password;
        assert!(!page.enable_now("other", &images, false));
        assert!(page.enable_now("ocr", &images, false));
        assert!(!page.enable_now("ocr", &images, false));
        // Refused: setting it up later by hand enables nothing.
        images.protection = Protection::None;
        page.ticked("ocr", true, &images);
        page.change_open = false;
        assert!(!page.enable_now("ocr", &images, true));
        images.protection = Protection::Password;
        assert!(!page.enable_now("ocr", &images, false));
        // Unticked again: nothing waits and nothing typed is kept.
        images.protection = Protection::None;
        page.ticked("ocr", true, &images);
        eframe::egui::TextBuffer::insert_text(&mut page.password, "letters", 0);
        page.ticked("ocr", false, &images);
        assert!(!page.change_open && !page.waits("ocr") && page.password.is_empty());
    }

    #[test]
    fn what_is_typed_is_empty_after_it_was_used() {
        use eframe::egui::TextBuffer;
        let mut page = PluginsPage::default();
        for secret in [
            &mut page.password,
            &mut page.password_again,
            &mut page.old_password,
            &mut page.unlock_password,
            &mut page.keep_password,
        ] {
            secret.insert_text("letters", 0);
        }
        let missing = |page: &PluginsPage| page.missing(Protection::Password, Protection::KeyFile);
        assert!(missing(&page).unwrap().contains("key file"));
        let missing = |page: &PluginsPage| page.missing(Protection::None, Protection::Password);
        assert!(missing(&page).unwrap().contains("8 characters"));
        page.password.insert_text("x", 0);
        assert!(missing(&page).unwrap().contains("do not match"));
        page.password_again.insert_text("x", 0);
        assert_eq!(missing(&page), None);
        page.old_password.wipe();
        let change = page.missing(Protection::Password, Protection::Password);
        assert!(change.unwrap().contains("current password"));
        page.forget_typed();
        for secret in [
            &page.password,
            &page.password_again,
            &page.old_password,
            &page.unlock_password,
            &page.keep_password,
        ] {
            assert!(secret.is_empty());
        }
    }
}
