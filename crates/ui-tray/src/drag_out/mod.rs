//! Dragging result rows out of the window into another program, as from
//! the file manager. The rows are gathered and their files looked up while
//! the button is held; then the system's own drag takes over. What a drop
//! does with the files is up to the program they are dropped on: nothing
//! is deleted or moved here.

use crate::actions;
use crate::copying::Item;
use crate::model::Gathered;
use crate::selection::usable;
use core_protocol::message::ResultRow;
use eframe::egui;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[cfg(windows)]
#[path = "windows.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "linux.rs"]
mod imp;

pub use imp::{Files, Starter};

/// How far the mouse moves with the button held before a press is a drag;
/// up to here it is a click, as egui counts it.
const MOVED: f32 = 6.0;

const NONE_USABLE: &str =
    "Nothing was dragged: the drive is not connected or the path is too long.";
const NONE_THERE: &str = "Nothing was dragged: the files are no longer there.";

/// Whether the left button went down on the row of `response` in this frame.
pub fn pressed(ui: &egui::Ui, response: &egui::Response) -> bool {
    response.is_pointer_button_down_on() && ui.input(|i| i.pointer.primary_pressed())
}

/// The release of the left button, for egui: the system keeps it when it
/// takes a drag over. Told outside the window, it clicks nothing.
pub fn release(input: &egui::RawInput) -> egui::Event {
    egui::Event::PointerButton {
        pos: egui::pos2(-1.0, -1.0),
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: input.modifiers,
    }
}

/// Hands files to the system's drag.
pub trait Start {
    type Files: Send + 'static;
    /// Looks the files up, on a thread of its own; the ones that are gone
    /// are left out. `None` when none is left.
    fn find(paths: Vec<PathBuf>) -> io::Result<Option<Self::Files>>;
    /// Starts the drag; `false` when the button was already let go. On
    /// Windows it returns once the drag has ended.
    fn start(&mut self, files: Self::Files) -> io::Result<bool>;
}

enum Stage<F> {
    Idle,
    /// The button went down on this row of this list.
    Pressed {
        row: u32,
        generation: u64,
        file: Option<PathBuf>,
    },
    /// The button went down on a row of the paired computers' table: what
    /// would be dragged.
    PressedPaired(Vec<Item>),
    /// Waits for rows that have not arrived.
    Gathering {
        ranges: Vec<Range<u32>>,
        generation: u64,
    },
    Finding(Receiver<io::Result<Option<F>>>),
    /// Done with this press of the button.
    Over,
}

/// What the mouse did with the pressed row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pull {
    No,
    Row(u32),
    /// Another list came since the press, and the file is not found in it,
    /// so nothing is dragged.
    ListChanged,
}

/// What a [`DragOut::step`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// The system has taken the drag over, and with it the release of the
    /// button, which the window does not see.
    Started,
    /// The list changed before its rows were in.
    ListChanged,
    Refused(String),
    /// The system failed; it may have kept the release of the button, as
    /// with [`Step::Started`].
    Failed(String),
}

/// One drag at a time, from the pull to the system taking over.
pub struct DragOut<S: Start> {
    stage: Stage<S::Files>,
    starter: S,
}

impl<S: Start> DragOut<S> {
    pub fn new(starter: S) -> Self {
        Self {
            stage: Stage::Idle,
            starter,
        }
    }

    /// Whether the button is held on a row; the rows stay as they are
    /// meanwhile.
    pub fn is_on(&self) -> bool {
        !matches!(self.stage, Stage::Idle)
    }

    /// `file`: the row's, to find it again when another list comes before
    /// the pull; `None` when more than this row would be dragged.
    pub fn press(&mut self, row: u32, generation: u64, file: Option<PathBuf>) {
        self.stage = Stage::Pressed {
            row,
            generation,
            file,
        };
    }

    /// Tells the pressed row once the mouse has pulled it far enough.
    /// `generation` is the list's now, `find` tells a file's row in it.
    pub fn pulled(
        &mut self,
        ctx: &egui::Context,
        generation: u64,
        find: impl FnOnce(&Path) -> Option<u32>,
    ) -> Pull {
        let Stage::Pressed {
            row,
            generation: of,
            file,
        } = &self.stage
        else {
            return Pull::No;
        };
        if !far_enough(ctx) {
            return Pull::No;
        }
        let now = if *of == generation {
            Some(*row)
        } else {
            file.as_deref().and_then(find)
        };
        match now {
            Some(row) => Pull::Row(row),
            None => {
                self.stage = Stage::Over;
                Pull::ListChanged
            }
        }
    }

    /// Files of paired computers, dragged when the mouse pulls them.
    pub fn press_paired(&mut self, items: Vec<Item>) {
        self.stage = Stage::PressedPaired(items);
    }

    /// Tells the files of [`Self::press_paired`], once, when the mouse has
    /// pulled them far enough; [`Self::begin_with`] goes on.
    pub fn pulled_paired(&mut self, ctx: &egui::Context) -> Option<Vec<Item>> {
        let Stage::PressedPaired(items) = &mut self.stage else {
            return None;
        };
        let items = far_enough(ctx).then(|| std::mem::take(items))?;
        self.stage = Stage::Over;
        Some(items)
    }

    /// Drags the files that `find` gives, called on a thread of its own.
    pub fn begin_with(
        &mut self,
        find: impl FnOnce() -> io::Result<Option<S::Files>> + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Step {
        self.stage = Stage::Over;
        let (tell, found) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("drag-files".into())
            .spawn(move || {
                let _ = tell.send(find());
                wake();
            });
        match spawned {
            Ok(_) => {
                self.stage = Stage::Finding(found);
                Step::Nothing
            }
            Err(e) => Step::Refused(not_dragged(&e)),
        }
    }

    /// The pulled rows, to be gathered.
    pub fn begin(&mut self, ranges: Vec<Range<u32>>, generation: u64) {
        self.stage = Stage::Gathering { ranges, generation };
    }

    /// This press drags nothing.
    pub fn refuse(&mut self) {
        self.stage = Stage::Over;
    }

    /// Called in every frame. `held`: the left button is down; let go
    /// before the system took over, nothing happens. `wake` asks for
    /// another frame, from any thread.
    pub fn step(
        &mut self,
        held: bool,
        generation: u64,
        gather: impl FnOnce(&[Range<u32>]) -> Gathered,
        wake: impl FnOnce() + Send + 'static,
    ) -> Step {
        if !held {
            self.stage = Stage::Idle;
            return Step::Nothing;
        }
        match &self.stage {
            Stage::Idle | Stage::Pressed { .. } | Stage::PressedPaired(_) | Stage::Over => {
                Step::Nothing
            }
            Stage::Gathering {
                ranges,
                generation: of,
            } => {
                let gathered = if *of == generation {
                    gather(ranges)
                } else {
                    Gathered::Gone
                };
                match gathered {
                    Gathered::Waiting => Step::Nothing,
                    Gathered::Gone => {
                        self.stage = Stage::Over;
                        Step::ListChanged
                    }
                    Gathered::All(rows) => self.find(&rows, wake),
                }
            }
            Stage::Finding(found) => {
                let found = match found.try_recv() {
                    Ok(found) => found,
                    Err(TryRecvError::Empty) => return Step::Nothing,
                    Err(TryRecvError::Disconnected) => {
                        Err(io::Error::other("the files could not be looked up"))
                    }
                };
                self.stage = Stage::Over;
                let started = match found {
                    Ok(None) => return Step::Refused(NONE_THERE.into()),
                    Ok(Some(files)) => self.starter.start(files),
                    Err(e) => Err(e),
                };
                match started {
                    Ok(true) => Step::Started,
                    Ok(false) => Step::Nothing,
                    Err(e) => Step::Failed(not_dragged(&e)),
                }
            }
        }
    }

    fn find(&mut self, rows: &[ResultRow], wake: impl FnOnce() + Send + 'static) -> Step {
        self.stage = Stage::Over;
        let paths: Vec<PathBuf> = usable(rows)
            .iter()
            .map(|r| Path::new(&r.folder).join(&r.name))
            .collect();
        if paths.is_empty() {
            return Step::Refused(NONE_USABLE.into());
        }
        if let Some(refusal) = actions::name_refusal(&paths) {
            return Step::Refused(refusal);
        }
        self.begin_with(move || S::find(paths), wake)
    }
}

/// Whether the mouse, with the button held, is away from where it went
/// down. A finger scrolls the list instead.
fn far_enough(ctx: &egui::Context) -> bool {
    ctx.input(|i| {
        let p = &i.pointer;
        p.primary_down()
            && !i.any_touches()
            && p.press_origin()
                .zip(p.latest_pos())
                .is_some_and(|(from, to)| from.distance(to) > MOVED)
    })
}

fn not_dragged(e: &io::Error) -> String {
    format!("The files could not be dragged: {e}.")
}

#[cfg(test)]
mod tests;
