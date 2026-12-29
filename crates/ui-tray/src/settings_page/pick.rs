//! The file and folder dialogs of Settings. A dialog runs on a thread of
//! its own, so the window goes on while it is open; what was chosen is
//! taken up in the next frame. One is open at a time.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

use eframe::egui;

use super::indexing::ADD;
use crate::Window;

/// What a dialog is for.
pub(crate) enum Pick {
    /// The drive to index, or any folder on it.
    Drive,
    /// The folder to index.
    Folder,
    /// Folders to exclude from this location; opens in its top folder.
    Excluded(u32, String),
    /// The key file encryption uses.
    KeyFile,
    /// A program of the command that is open, by its number in the form.
    Program(u64),
    /// A folder or a file for the arguments of that program.
    ArgumentFolder(u64),
    ArgumentFile(u64),
    /// Where the new key file goes.
    NewKeyFile,
    /// The key file of this paired computer.
    TheirKeyFile(String),
}

/// The dialog that is open, and where its answer comes in.
pub(crate) type Picking = (Pick, Receiver<Vec<PathBuf>>);

impl Pick {
    /// What is chosen; nothing when it is cancelled.
    fn ask(&self) -> impl FnOnce() -> Vec<PathBuf> + Send + 'static {
        let top = match self {
            Self::Excluded(_, top) => Some(top.clone()),
            _ => None,
        };
        let (title, ask): (_, fn(rfd::FileDialog) -> Option<PathBuf>) = match self {
            Self::Drive => (
                "Choose the drive to index, or any folder on it",
                rfd::FileDialog::pick_folder,
            ),
            Self::Folder => ("Choose the folder to index", rfd::FileDialog::pick_folder),
            // Many, below.
            Self::Excluded(..) => ("Choose the folders to exclude", |_| None),
            Self::KeyFile | Self::TheirKeyFile(_) => {
                ("Choose the key file", rfd::FileDialog::pick_file)
            }
            Self::Program(_) => ("Choose the program or script", rfd::FileDialog::pick_file),
            Self::ArgumentFolder(_) => ("Choose a folder", rfd::FileDialog::pick_folder),
            Self::ArgumentFile(_) => ("Choose a file", rfd::FileDialog::pick_file),
            Self::NewKeyFile => ("Save the new key file", |d| {
                d.set_file_name("centersearch-plugins.key").save_file()
            }),
        };
        move || {
            let dialog = rfd::FileDialog::new().set_title(title);
            match top {
                Some(top) => dialog.set_directory(top).pick_folders().unwrap_or_default(),
                None => ask(dialog).into_iter().collect(),
            }
        }
    }
}

impl Window {
    /// Opens the dialog, unless one is open.
    pub(super) fn pick(&mut self, ctx: &egui::Context, what: Pick) {
        if self.picking.is_some() {
            return;
        }
        let (tell, answer) = mpsc::channel();
        let ask = what.ask();
        let ctx = ctx.clone();
        let spawned = std::thread::Builder::new()
            .name("choose-file".into())
            .spawn(move || {
                let _ = tell.send(ask());
                ctx.request_repaint();
            });
        if spawned.is_ok() {
            self.picking = Some((what, answer));
        }
    }

    /// Takes up what was chosen, once the dialog has closed.
    pub(crate) fn picked(&mut self, ctx: &egui::Context) {
        let answer = match &self.picking {
            None => return,
            Some((_, answer)) => match answer.try_recv() {
                Err(TryRecvError::Empty) => return,
                Ok(paths) => paths,
                Err(TryRecvError::Disconnected) => Vec::new(),
            },
        };
        match (self.picking.take(), answer.as_slice()) {
            (None, _) | (_, []) => {}
            (Some((Pick::Excluded(volume, _), _)), chosen) => self.exclude(volume, chosen),
            (Some((what, _)), [path, ..]) => self.take_up(ctx, &what, path),
        }
    }

    fn exclude(&mut self, volume: u32, chosen: &[PathBuf]) {
        let sources = self.model.status.iter().flat_map(|s| &s.sources);
        let network = sources.clone().any(|s| s.volume == volume && s.network);
        let chosen = chosen.iter().map(|path| {
            let path = path.display().to_string();
            // On a mapped drive: the location goes by its share's path.
            if network {
                ui_tray::network_path(&path)
            } else {
                path
            }
        });
        let chosen = chosen.collect();
        self.asks_at(ADD);
        self.model.add_excluded(volume, chosen);
    }

    fn take_up(&mut self, ctx: &egui::Context, what: &Pick, path: &Path) {
        let text = path.display().to_string();
        match what {
            Pick::Drive => {
                self.asks_at(ADD);
                let top = ui_tray::drive_top(path);
                self.model.add_drive(top.display().to_string());
            }
            Pick::Folder => {
                self.asks_at(ADD);
                self.model.add_folder(text);
            }
            Pick::Excluded(volume, _) => self.exclude(*volume, &[path.to_owned()]),
            Pick::Program(id) => {
                if let Some(edit) = &mut self.command_open {
                    edit.program_chosen(ctx, *id, text);
                }
            }
            Pick::ArgumentFolder(id) | Pick::ArgumentFile(id) => {
                let folder = matches!(what, Pick::ArgumentFolder(_));
                if let Some(edit) = &mut self.command_open {
                    edit.argument_chosen(ctx, *id, &text, folder);
                }
            }
            Pick::KeyFile => self.plugins_page.key_file_chosen(text),
            Pick::NewKeyFile => self.plugins_page.key_file_made(path),
            Pick::TheirKeyFile(machine) => {
                if let Some(row) = self.text_key.as_mut().filter(|r| r.machine == *machine) {
                    row.key_file = text;
                }
            }
        }
    }
}
