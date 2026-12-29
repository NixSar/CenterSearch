//! Settings > Right-click menu: the user's own commands in the results'
//! right-click menu, as a list; Edit opens one. Saved in `actions.toml`.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;
use ui_tray::actions::custom::{self, CustomAction, MAX_STEPS, Run, Step};
use ui_tray::actions::program::{self, Found};
use ui_tray::actions::store::MAX_ACTIONS;
use ui_tray::say;

use super::pick::Pick;
use super::table::Table;
use super::{MENU, between, gap, line, line_height};
use crate::Window;

/// The width kept for the number of a program, and for the labels.
const NUMBER: f32 = 18.0;
const LABEL: f32 = 74.0;

/// The command that is open for editing: its place in the list, none for a
/// new one, and why saving it was refused.
pub(crate) struct CommandEdit {
    at: Option<usize>,
    name: String,
    console: bool,
    steps: Vec<StepEdit>,
    /// "Save" was clicked: it is saved once every program was looked for.
    saving: bool,
    refused: Option<String>,
}

/// One program of the command.
struct StepEdit {
    /// No other program of any form has it: a file dialog may answer after
    /// its form was closed.
    id: u64,
    step: Step,
    /// The program that was looked for, and what that gave.
    looked: String,
    found: Found,
    /// The answer to come, and whether the full path goes into the box.
    coming: Option<(Receiver<Found>, bool)>,
    /// The arguments as they are shown, with `[full path]` for `{path}`.
    text: String,
    /// Where the cursor was in there last, in characters.
    cursor: Option<usize>,
    /// The folders put in, as they stand in the line.
    folders: Vec<String>,
    /// It runs once with all files, not once for each.
    all: bool,
    /// "Custom" is chosen for what goes around the files, or between them.
    own_enclosed: bool,
    own_separator: bool,
    /// It was saved without a program, as a command line of its own.
    line: bool,
}

impl CommandEdit {
    fn new(ctx: &egui::Context, at: Option<usize>, action: CustomAction) -> Self {
        let mut edit = Self {
            at,
            name: action.name,
            console: action.console,
            steps: Vec::new(),
            saving: false,
            refused: None,
        };
        for mut step in action.steps {
            // The files were added at the end without a word.
            if !step.has_slot() {
                let space = if step.arguments.is_empty() { "" } else { " " };
                step.arguments += space;
                step.arguments += "{paths}";
            }
            let line = step.program.is_empty();
            edit.add(step, line);
        }
        if edit.steps.is_empty() {
            edit.add_new();
        }
        for s in &mut edit.steps {
            s.look(ctx, false);
        }
        edit
    }

    /// A program that gets the files one at a time.
    fn add_new(&mut self) {
        let step = Step {
            arguments: "{path}".into(),
            ..Step::default()
        };
        self.add(step, false);
    }

    fn add(&mut self, step: Step, line: bool) {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        self.steps.push(StepEdit {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            line,
            text: custom::shown(&step.arguments),
            folders: Vec::new(),
            all: step.runs() == Run::AllFiles,
            own_enclosed: !ENCLOSED
                .iter()
                .any(|e| (e.1, e.2) == (step.before.as_str(), step.after.as_str())),
            own_separator: !SEPARATORS.iter().any(|e| e.1 == step.separator),
            step,
            looked: String::new(),
            found: Found::default(),
            coming: None,
            cursor: None,
        });
    }

    /// "Browse…" gave this file.
    pub fn program_chosen(&mut self, ctx: &egui::Context, id: u64, path: String) {
        if let Some(s) = self.steps.iter_mut().find(|s| s.id == id) {
            s.step.program = path;
            s.look(ctx, true);
            self.refused = None;
        }
    }

    /// A folder or file was chosen for the arguments of this program.
    /// "A folder…" or "Another file…" gave this.
    pub fn argument_chosen(&mut self, ctx: &egui::Context, id: u64, path: &str, folder: bool) {
        let Some(s) = self.steps.iter_mut().find(|s| s.id == id) else {
            return;
        };
        if cfg!(windows) && path.contains('%') {
            self.refused = Some(format!(
                "{path} cannot be used, because its name contains %. Choose another."
            ));
            return;
        }
        if custom::kept(path) != path {
            self.refused = Some(format!(
                "{path} cannot be used, because its name contains one of the names under \
                 \"Put in\". Choose another."
            ));
            return;
        }
        let quoted = custom::quote(path, custom::Shell::here());
        s.put_in(ctx, &quoted);
        if folder {
            s.folders.push(quoted);
        }
        self.refused = None;
    }

    fn action(&self) -> CustomAction {
        CustomAction {
            name: self.name.clone(),
            console: self.console,
            steps: self.steps.iter().map(StepEdit::kept).collect(),
        }
    }
}

impl StepEdit {
    /// Looks for the program on a thread of its own: a network folder can
    /// take long to answer.
    fn look(&mut self, ctx: &egui::Context, put_in: bool) {
        self.looked.clone_from(&self.step.program);
        self.found = Found::default();
        self.coming = None;
        if self.looked.trim().is_empty() {
            return;
        }
        let (tell, coming) = mpsc::channel();
        let (text, ctx) = (self.looked.clone(), ctx.clone());
        let spawned = std::thread::Builder::new()
            .name("find-program".into())
            .spawn(move || {
                let _ = tell.send(program::find(&text));
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.coming = Some((coming, put_in));
        }
    }

    /// Takes up what the look gave, unless the program was changed since.
    fn take(&mut self) {
        let Some((coming, put_in)) = &self.coming else {
            return;
        };
        let found = match coming.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Found::default(),
        };
        if self.step.program == self.looked {
            if *put_in && !found.program.is_empty() {
                self.step.program.clone_from(&found.program);
                self.looked.clone_from(&found.program);
            }
            self.found = found;
        }
        self.coming = None;
    }

    /// What it is run with, once that is known for the program in the box.
    fn with(&self) -> &[String] {
        if self.step.program == self.looked {
            &self.found.with
        } else {
            &[]
        }
    }

    fn text_id(&self) -> egui::Id {
        egui::Id::new(("command-arguments", self.id))
    }

    /// The program as it is saved.
    fn kept(&self) -> Step {
        let mut step = self.step.clone();
        if !self.all {
            step.separator.clear();
        }
        step
    }

    fn text_changed(&mut self) {
        self.step.arguments = custom::kept(&self.text);
        if self.step.has_slot() {
            self.all = self.step.runs() == Run::AllFiles;
        }
    }

    /// Whether the program runs once for each file or once with all.
    fn runs(&mut self, ui: &mut egui::Ui) {
        let mut all = self.all;
        line(ui, |ui| {
            ui.radio_value(&mut all, false, "Once for each file");
            ui.radio_value(&mut all, true, "Once with all files");
        });
        if all != self.all {
            self.set_all(all);
        }
    }

    /// Each name in the line becomes its like for all files, or for one.
    fn set_all(&mut self, all: bool) {
        // One typed as `{path}` too.
        self.text = custom::shown(&custom::kept(&self.text));
        for (one, many) in EACH.iter().zip(ALL) {
            let (from, to) = if all { (one, many) } else { (many, one) };
            if all {
                // Each of several files gets quotation marks of its own.
                self.text = self.text.replace(&format!("\"{}\"", from.2), to.2);
            }
            self.text = self.text.replace(from.2, to.2);
        }
        if !all {
            self.text = self.text.replace(ALL[LIST].2, EACH[0].2);
        }
        self.all = all;
        self.cursor = None;
        self.text_changed();
    }

    /// What goes around each file.
    fn enclosed(&mut self, ui: &mut egui::Ui) {
        let step = &mut self.step;
        line(ui, |ui| {
            let now = ENCLOSED
                .iter()
                .find(|e| !self.own_enclosed && (e.1, e.2) == (&step.before, &step.after));
            egui::ComboBox::from_id_salt(("command-enclosed", self.id))
                .selected_text(now.map_or(CUSTOM, |e| e.0))
                .show_ui(ui, |ui| {
                    for e in ENCLOSED {
                        let chosen = now.is_some_and(|n| n.0 == e.0);
                        if ui.selectable_label(chosen, e.0).clicked() {
                            self.own_enclosed = false;
                            step.before = e.1.into();
                            step.after = e.2.into();
                        }
                    }
                    if ui.selectable_label(now.is_none(), CUSTOM).clicked() {
                        self.own_enclosed = true;
                    }
                });
            if self.own_enclosed {
                short_box(ui, &mut step.before);
                ui.label("File");
                short_box(ui, &mut step.after);
            }
        });
    }

    /// What goes between two files.
    fn separator(&mut self, ui: &mut egui::Ui) {
        let separator = &mut self.step.separator;
        line(ui, |ui| {
            let now = SEPARATORS
                .iter()
                .find(|e| !self.own_separator && e.1 == separator);
            egui::ComboBox::from_id_salt(("command-separator", self.id))
                .selected_text(now.map_or(CUSTOM, |e| e.0))
                .show_ui(ui, |ui| {
                    for e in SEPARATORS {
                        let chosen = now.is_some_and(|n| n.0 == e.0);
                        if ui.selectable_label(chosen, e.0).clicked() {
                            self.own_separator = false;
                            *separator = e.1.into();
                        }
                    }
                    if ui.selectable_label(now.is_none(), CUSTOM).clicked() {
                        self.own_separator = true;
                    }
                });
            if self.own_separator {
                short_box(ui, separator);
            }
        });
    }

    /// The line the program is started with: its name, and a text box with
    /// `[full path]` where the file goes.
    fn arguments(&mut self, ui: &mut egui::Ui) {
        let id = self.text_id();
        line(ui, |ui| {
            let name = std::path::Path::new(&self.step.program).file_name();
            if let Some(name) = name {
                ui.label(egui::RichText::new(name.to_string_lossy()).monospace());
            }
            whole_names(ui.ctx(), id, &self.text);
            let mut paint = |ui: &egui::Ui, text: &dyn egui::TextBuffer, _: f32| {
                ui.painter().layout_job(painted(ui, text.as_str()))
            };
            let r = ui.add(
                egui::TextEdit::singleline(&mut self.text)
                    .id(id)
                    .layouter(&mut paint)
                    .desired_width(f32::INFINITY),
            );
            if r.changed() {
                self.text_changed();
            }
            if r.has_focus() {
                self.cursor = egui::TextEdit::load_state(ui.ctx(), id)
                    .and_then(|s| s.cursor.char_range())
                    .map(|c| c.primary.index);
            }
        });
    }

    /// The buttons that put something at the cursor. Gives the dialog that
    /// was asked for.
    fn put_in_row(&mut self, ui: &mut egui::Ui) -> Option<Pick> {
        let mut pick = None;
        line(ui, |ui| {
            for (_, _, name) in if self.all { ALL } else { EACH } {
                if ui.button(*name).clicked() {
                    self.put_in(ui.ctx(), name);
                }
            }
            if ui.button("A folder…").clicked() {
                pick = Some(Pick::ArgumentFolder(self.id));
            }
            if ui.button("Another file…").clicked() {
                pick = Some(Pick::ArgumentFile(self.id));
            }
        });
        pick
    }

    /// Puts this at the cursor, or at the end. A name goes into the folder
    /// before it; anything else is kept apart by a space.
    fn put_in(&mut self, ctx: &egui::Context, new: &str) {
        let count = self.text.chars().count();
        let cursor = self.cursor.unwrap_or(count).min(count);
        let cut = self
            .text
            .char_indices()
            .nth(cursor)
            .map_or(self.text.len(), |(byte, _)| byte);
        let (before, after) = self.text.split_at(cut);
        let folder =
            before.ends_with(EACH[3].2) || self.folders.iter().any(|f| before.ends_with(f));
        let name = [EACH[1].2, EACH[2].2].contains(&new);
        let root = |b: &str| b[..b.len() - 1].ends_with(std::path::MAIN_SEPARATOR);
        let between = match before.chars().last() {
            Some(_) if folder && name && root(before) => "",
            Some(_) if folder && name => std::path::MAIN_SEPARATOR_STR,
            Some(']') => " ",
            Some('"' | '\'') if custom::closed_quote(before) => " ",
            Some(c) if c.is_alphanumeric() => " ",
            _ => "",
        };
        let apart = after
            .chars()
            .next()
            .is_some_and(|c| c.is_alphanumeric() || "-[\"".contains(c));
        let start = format!("{before}{between}{new}{}", if apart { " " } else { "" });
        let at = start.chars().count();
        self.text = start + after;
        self.text_changed();
        let id = self.text_id();
        let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
        let cursor = egui::text::CCursorRange::one(egui::text::CCursor::new(at));
        state.cursor.set_char_range(Some(cursor));
        state.store(ctx, id);
        ctx.memory_mut(|m| m.request_focus(id));
        self.cursor = Some(at);
    }

    /// Why it cannot be saved like this.
    fn missing(&self) -> Option<&'static str> {
        if self.step.program.trim().is_empty() && !self.line {
            return Some("Choose a program.");
        }
        if !self.step.has_slot() {
            return Some("The command has no file in it. Click one under \"Put in\".");
        }
        if self.own_enclosed && self.step.before.is_empty() && self.step.after.is_empty() {
            return Some("Enclosed: type what goes before and after each file.");
        }
        if self.all && self.own_separator && self.step.separator.is_empty() {
            return Some("Separator: type what goes between the files.");
        }
        None
    }
}

/// The names for one file, and those for all; the last of these is the list
/// file.
const EACH: &[(&str, Run, &str)] = custom::PLACEHOLDERS.split_at(4).0;
const ALL: &[(&str, Run, &str)] = custom::PLACEHOLDERS.split_at(4).1;
const LIST: usize = 4;

/// The widest a command's name and its programs are shown.
const COMMAND_NAME: f32 = 300.0;
const COMMAND_RUNS: f32 = 480.0;

const CUSTOM: &str = "Custom";
/// What can go around each file: as it is called, before and after it.
const ENCLOSED: [(&str, &str, &str); 5] = [
    ("\"File\"", "", ""),
    ("'File'", "'", "'"),
    ("(File)", "(", ")"),
    ("[File]", "[", "]"),
    ("{File}", "{", "}"),
];
/// What can go between two files.
const SEPARATORS: [(&str, &str); 3] = [("Space", ""), ("Comma", ","), ("Semicolon", ";")];

/// A box for a few characters of the user's own.
fn short_box(ui: &mut egui::Ui, text: &mut String) {
    ui.add(
        egui::TextEdit::singleline(text)
            .font(egui::TextStyle::Monospace)
            .char_limit(custom::MAX_AROUND_CHARS)
            .desired_width(60.0),
    );
}

/// Backspace after a `[full path]`, and Delete before one, take all of it: it is
/// selected before the key is used.
fn whole_names(ctx: &egui::Context, id: egui::Id, text: &str) {
    let (back, delete) = ctx.input(|i| {
        (
            i.key_pressed(egui::Key::Backspace),
            i.key_pressed(egui::Key::Delete),
        )
    });
    if !(back || delete) || !ctx.memory(|m| m.has_focus(id)) {
        return;
    }
    let Some(mut state) = egui::TextEdit::load_state(ctx, id) else {
        return;
    };
    let Some(range) = state.cursor.char_range().filter(|r| r.is_empty()) else {
        return;
    };
    let at = range.primary.index;
    let before: String = text.chars().take(at).collect();
    let after: String = text.chars().skip(at).collect();
    let name = custom::PLACEHOLDERS
        .iter()
        .map(|p| p.2)
        .find(|n| (back && before.ends_with(n)) || (delete && after.starts_with(n)));
    if let Some(name) = name {
        let len = name.chars().count();
        let (from, to) = if back { (at - len, at) } else { (at, at + len) };
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::new(from),
                egui::text::CCursor::new(to),
            )));
        state.store(ctx, id);
    }
}

/// The line with every `[full path]` in another colour.
fn painted(ui: &egui::Ui, text: &str) -> egui::text::LayoutJob {
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let plain = egui::TextFormat::simple(font.clone(), ui.visuals().text_color());
    let marked = egui::TextFormat::simple(font, ui.visuals().hyperlink_color);
    let mut job = egui::text::LayoutJob::default();
    let mut rest = text;
    while let Some((at, name)) = custom::PLACEHOLDERS
        .iter()
        .filter_map(|p| Some((rest.find(p.2)?, p.2)))
        .min()
    {
        job.append(&rest[..at], 0.0, plain.clone());
        job.append(name, 0.0, marked.clone());
        rest = &rest[at + name.len()..];
    }
    job.append(rest, 0.0, plain);
    job
}

/// A row of the form: the number of the program, a label, and the rest.
fn row(ui: &mut egui::Ui, number: &str, label: &str, rest: impl FnOnce(&mut egui::Ui)) {
    row_of(ui, line_height(ui), number, label, rest);
}

/// The same, the first line of the rest this high.
fn row_of(
    ui: &mut egui::Ui,
    height: f32,
    number: &str,
    label: &str,
    rest: impl FnOnce(&mut egui::Ui),
) {
    ui.horizontal_top(|ui| {
        for (width, text) in [
            (NUMBER, egui::RichText::new(number).strong()),
            (LABEL, egui::RichText::new(label)),
        ] {
            let left = egui::Layout::left_to_right(egui::Align::Center);
            ui.allocate_ui_with_layout(egui::vec2(width, height), left, |ui| {
                ui.set_min_width(width);
                ui.label(text);
            });
        }
        ui.vertical(rest);
    });
}

/// A program as the list of commands shows it: its name and its line.
fn shown(step: &Step) -> String {
    let name = std::path::Path::new(&step.program).file_name();
    let name = name.map(|n| n.to_string_lossy().into_owned());
    let line = custom::shown(&step.arguments);
    let both = [name.unwrap_or_default(), line];
    both.join(" ").trim().to_owned()
}

impl Window {
    pub(super) fn commands(&mut self, ui: &mut egui::Ui) {
        self.group(ui, MENU, "Custom commands", |s, ui| {
            for p in [&s.actions_problem, &s.actions_write_problem]
                .into_iter()
                .flatten()
            {
                say::error(ui, p);
            }
            say::explanation(
                ui,
                "Adds your own commands to the menu that opens when you right-click a result.",
            );
            say::danger(
                ui,
                "WARNING! These commands run other programs on your files. CenterSearch cannot \
                 undo what they do.",
            );
            let list = s.actions.list.clone();
            gap(ui);
            let columns = ["Name", "Runs", ""];
            let mut table = (!list.is_empty()).then(|| Table::new(ui, "commands", &columns));
            for (i, action) in list.iter().enumerate() {
                let Some(table) = &mut table else {
                    break;
                };
                let removed = table.row(ui, |row, ui| {
                    let name = egui::RichText::new(&action.name);
                    let r = row.text(ui, name, COMMAND_NAME);
                    s.mark(ui, MENU, &action.name, &r);
                    let programs: Vec<_> = action.steps.iter().map(shown).collect();
                    let programs = egui::RichText::new(programs.join("   then   ")).weak();
                    row.text(ui, programs, COMMAND_RUNS);
                    row.cell(ui, |ui| {
                        if s.button(ui, MENU, "Edit…").clicked() {
                            s.command_open =
                                Some(CommandEdit::new(ui.ctx(), Some(i), action.clone()));
                        }
                        s.button(ui, MENU, "Remove").clicked()
                    })
                });
                if s.command_open.as_ref().is_some_and(|e| e.at == Some(i)) {
                    s.command_form(ui);
                }
                if removed {
                    s.actions.remove(i);
                    s.command_open = None;
                    s.write_actions();
                    // The list changed: the rest is drawn next frame.
                    return;
                }
            }
            if let Some(table) = table {
                table.end(ui);
                between(ui);
            }
            if s.command_open.as_ref().is_some_and(|e| e.at.is_none()) {
                s.command_form(ui);
            } else if list.len() >= MAX_ACTIONS {
                let text = format!(
                    "There can be at most {MAX_ACTIONS} commands. Remove one to add another."
                );
                say::warning(ui, &text);
            } else if s.button(ui, MENU, "Add command…").clicked() {
                s.command_open = Some(CommandEdit::new(ui.ctx(), None, CustomAction::default()));
            }
        });
    }

    /// The command open for editing, with Save and Cancel.
    fn command_form(&mut self, ui: &mut egui::Ui) {
        let Some(edit) = &mut self.command_open else {
            return;
        };
        let before = edit.action();
        let mut browse = None;
        row(ui, "", "Name", |ui| {
            line(ui, |ui| {
                ui.add(egui::TextEdit::singleline(&mut edit.name).desired_width(240.0));
            });
        });
        let mut remove = None;
        let count = edit.steps.len();
        for (i, s) in edit.steps.iter_mut().enumerate() {
            s.take();
            ui.separator();
            row(ui, &(i + 1).to_string(), "Program", |ui| {
                line(ui, |ui| {
                    // Room for the two buttons beside it.
                    let width = (ui.available_width() - 160.0).clamp(160.0, 360.0);
                    let typed = ui.add(
                        egui::TextEdit::singleline(&mut s.step.program)
                            .id(egui::Id::new(("command-program", s.id)))
                            .hint_text("Paste the full path, or choose it")
                            .desired_width(width),
                    );
                    // Asked each frame: the one in which the focus goes is not
                    // always told.
                    if !typed.has_focus() && s.step.program != s.looked {
                        s.look(ui.ctx(), true);
                    }
                    if ui.button("Browse…").clicked() {
                        browse = Some(Pick::Program(s.id));
                    }
                    if count > 1 && ui.button("Remove").clicked() {
                        remove = Some(i);
                    }
                });
                if s.step.program == s.looked
                    && let Some(warning) = &s.found.warning
                {
                    say::warning(ui, warning);
                }
            });
            row(ui, "", "Runs", |ui| s.runs(ui));
            row(ui, "", "Enclosed", |ui| s.enclosed(ui));
            if s.all {
                row(ui, "", "Separator", |ui| s.separator(ui));
            }
            row(ui, "", "Command", |ui| {
                s.arguments(ui);
                if let Err(e) = custom::check_step(&s.kept()) {
                    say::warning(ui, &e);
                }
                if let Err(e) = custom::check_quotes(&s.step) {
                    say::warning(ui, e);
                }
                if custom::has_single_quote(&s.step, custom::Shell::here()) {
                    say::warning(
                        ui,
                        "' is not a quotation mark on Windows and is passed to the program as it is. Use \" instead.",
                    );
                }
            });
            row(ui, "", "Put in", |ui| {
                if let Some(pick) = s.put_in_row(ui) {
                    browse = Some(pick);
                }
            });
            let runs = custom::example(&s.kept(), s.with()).unwrap_or_default();
            if s.missing().is_none() && !runs.is_empty() {
                let height = ui.spacing().interact_size.y;
                row_of(ui, height, "", "Result", |ui| {
                    for line in runs {
                        ui.add(egui::Label::new(egui::RichText::new(line).monospace()).wrap());
                    }
                });
            }
        }
        if let Some(i) = remove {
            edit.steps.remove(i);
        }
        ui.separator();
        let more = edit.steps.len() < MAX_STEPS;
        let add = ui
            .add_enabled(more, egui::Button::new("Add program"))
            .on_hover_text("Runs when the one before it is done with all files")
            .on_disabled_hover_text(format!("A command has at most {MAX_STEPS} programs."));
        if add.clicked() {
            edit.add_new();
        }
        // Linux runs a console command in a terminal program.
        let terminal = cfg!(windows) || custom::terminal().is_some();
        ui.add_enabled(
            terminal,
            egui::Checkbox::new(&mut edit.console, "Show console window"),
        );
        if !terminal {
            say::warning(
                ui,
                "A console window needs Konsole, GNOME Terminal or xterm, and none of them is \
                 installed. Install one, then open this command again.",
            );
        }
        if edit.action() != before {
            edit.refused = None;
        }
        if let Some(refused) = &edit.refused {
            say::error(ui, refused);
        }
        let mut cancel = false;
        ui.horizontal(|ui| {
            edit.saving |= ui.button("Save").clicked();
            cancel = ui.button("Cancel").clicked();
        });
        if edit.saving {
            for s in &mut edit.steps {
                if s.step.program != s.looked {
                    s.look(ui.ctx(), true);
                }
            }
        }
        if cancel {
            self.command_open = None;
        } else if edit.saving && edit.steps.iter().all(|s| s.coming.is_none()) {
            self.save_command();
        }
        if let Some(pick) = browse {
            self.pick(ui.ctx(), pick);
        }
    }

    fn save_command(&mut self) {
        let Some(edit) = &mut self.command_open else {
            return;
        };
        edit.saving = false;
        let missing = edit.steps.iter().find_map(StepEdit::missing);
        if let Some(missing) = missing {
            edit.refused = Some(missing.to_owned());
            return;
        }
        let action = edit.action();
        let saved = match edit.at {
            Some(i) => self.actions.change(i, action),
            None => self.actions.add(action),
        };
        match saved {
            Ok(()) => {
                self.command_open = None;
                self.write_actions();
            }
            Err(e) => edit.refused = Some(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Event, Key, Modifiers, PointerButton, Pos2, Rect, vec2};

    /// One program of the form, drawn in memory.
    struct Row {
        ctx: egui::Context,
        edit: CommandEdit,
    }

    impl Row {
        fn new(arguments: &str) -> Self {
            let ctx = egui::Context::default();
            let step = Step {
                arguments: arguments.into(),
                ..Step::default()
            };
            let action = CustomAction {
                steps: vec![step],
                ..CustomAction::default()
            };
            let mut edit = CommandEdit::new(&ctx, None, action);
            edit.steps[0].step.program = "x".into();
            let mut row = Self { ctx, edit };
            row.frame(Vec::new());
            row.frame(Vec::new());
            row
        }

        fn frame(&mut self, events: Vec<Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 300.0))),
                events,
                ..egui::RawInput::default()
            };
            let s = &mut self.edit.steps[0];
            let _ = self.ctx.run_ui(input, |ui| {
                s.runs(ui);
                s.enclosed(ui);
                s.separator(ui);
                s.arguments(ui);
                let _ = s.put_in_row(ui);
            });
        }

        /// Clicks into the line, right of its text.
        fn click(&mut self) {
            let id = self.step().text_id();
            let pos = self.ctx.read_response(id).unwrap().rect.right_center() - vec2(4.0, 0.0);
            let button = |pressed| Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            };
            self.frame(vec![Event::PointerMoved(pos)]);
            self.frame(vec![button(true)]);
            self.frame(vec![button(false)]);
        }

        fn key(&mut self, key: Key) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }]);
        }

        fn put_in(&mut self, name: &str) {
            let ctx = self.ctx.clone();
            self.step().put_in(&ctx, name);
            self.frame(Vec::new());
        }

        fn step(&mut self) -> &mut StepEdit {
            &mut self.edit.steps[0]
        }
    }

    #[test]
    fn the_line_is_typed_with_the_file_where_the_cursor_is() {
        let mut row = Row::new("{path}");
        assert_eq!(row.step().text, "[full path]");
        row.click();
        // One key takes all of a name.
        row.key(Key::Backspace);
        assert_eq!(row.step().text, "");
        assert!(row.step().missing().unwrap().contains("no file"));
        row.frame(vec![Event::Text("-i ".into())]);
        row.put_in("[full path]");
        row.frame(vec![Event::Text(" -p".into())]);
        assert_eq!(row.step().text, "-i [full path] -p");
        assert_eq!(row.step().step.arguments, "-i {path} -p");
        assert!(row.step().missing().is_none());
        // Again, as often as needed.
        row.put_in("[file name]");
        row.put_in("[file name]");
        assert_eq!(row.step().step.arguments, "-i {path} -p {name} {name}");
        // Delete takes all of the one after the cursor.
        for _ in 0.."[file name]".len() {
            row.key(Key::ArrowLeft);
        }
        row.key(Key::Delete);
        assert_eq!(row.step().step.arguments, "-i {path} -p {name} ");
    }

    #[test]
    fn every_name_has_its_like_for_all_files() {
        let mut row = Row::new(r#"{path} "{name}" {stem} {folder}"#);
        assert!(!row.step().all);
        row.step().set_all(true);
        assert_eq!(
            row.step().step.arguments,
            "{paths} {names} {stems} {folders}"
        );
        assert!(row.step().all);
        row.step().text += " [list file]";
        row.step().set_all(false);
        assert_eq!(
            row.step().step.arguments,
            "{path} {name} {stem} {folder} {path}"
        );
        row.step().text = "-i {path}".into();
        row.step().text_changed();
        row.step().set_all(true);
        assert_eq!(row.step().text, "-i [full paths]");
        // Typed by hand, a name says it too.
        row.step().text = "[file names]".into();
        row.step().text_changed();
        assert!(row.step().all);
        // Without a file in the line the choice stays.
        row.step().text.clear();
        row.step().text_changed();
        assert!(row.step().all);
    }

    #[test]
    fn a_name_goes_into_the_chosen_folder() {
        let ctx = egui::Context::default();
        let sep = std::path::MAIN_SEPARATOR;
        let (own, root) = if cfg!(windows) {
            (r"D:\My Out", "D:\\")
        } else {
            ("/my out", "/")
        };
        for (folder, between) in [(own, sep.to_string()), (root, String::new())] {
            let mut row = Row::new("{path} -o ");
            let id = row.step().id;
            row.edit.argument_chosen(&ctx, id, folder, true);
            row.step().put_in(&ctx, "[file name]");
            let quoted = custom::quote(folder, custom::Shell::here());
            assert_eq!(
                row.step().text,
                format!("[full path] -o {quoted}{between}[file name]")
            );
        }
        // After a file, and with the names of all files, they are apart.
        let file = custom::quote(own, custom::Shell::here());
        for (arguments, folder, name) in [
            ("{path}", false, "[file name]"),
            ("{paths}", true, "[file names]"),
        ] {
            let mut row = Row::new(arguments);
            let before = row.step().text.clone();
            let id = row.step().id;
            row.edit.argument_chosen(&ctx, id, own, folder);
            row.step().put_in(&ctx, name);
            assert_eq!(row.step().text, format!("{before} {file} {name}"));
        }
        let mut row = Row::new("{path}");
        let id = row.step().id;
        row.edit
            .argument_chosen(&ctx, id, &format!("{own}{sep}[folder]"), true);
        assert!(row.edit.refused.is_some());
        assert_eq!(row.step().text, "[full path]");
    }

    #[test]
    fn saved_commands_open_with_what_they_send() {
        // One that got its files at the end shows them.
        let mut row = Row::new("-a");
        assert_eq!(row.step().text, "-a [full paths]");
        assert!(row.step().all && !row.step().own_enclosed && !row.step().own_separator);
        // The separator of a program that gets one file is not kept.
        row.step().step.separator = ";".into();
        assert_eq!(row.step().kept().separator, ";");
        row.step().set_all(false);
        assert_eq!(row.step().kept().separator, "");
        // "Custom" needs something typed.
        row.step().own_enclosed = true;
        assert!(row.step().missing().unwrap().starts_with("Enclosed"));
        row.step().step.before = "<".into();
        assert!(row.step().missing().is_none());
        row.step().set_all(true);
        row.step().own_separator = true;
        row.step().step.separator.clear();
        assert!(row.step().missing().unwrap().starts_with("Separator"));
        // Opened again it is "Custom" with what was typed.
        row.step().step.separator = "|".into();
        let mut again = CommandEdit::new(&row.ctx, None, row.edit.action());
        let s = again.steps.remove(0);
        assert!(s.own_enclosed && s.own_separator && s.all);
        assert_eq!((&*s.step.before, &*s.step.separator), ("<", "|"));
    }

    #[test]
    fn the_list_shows_the_names_of_the_form() {
        let step = Step {
            program: if cfg!(windows) {
                r"C:\Tools\Topaz Photo.exe"
            } else {
                "/opt/Topaz Photo.exe"
            }
            .into(),
            arguments: "-i {paths} -p".into(),
            ..Step::default()
        };
        assert_eq!(shown(&step), "Topaz Photo.exe -i [full paths] -p");
    }
}
