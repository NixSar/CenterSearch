//! What is kept for an image, and the limits each record is held to. The
//! limits are core-protocol's, so nothing a worker may send is too large
//! to store and nothing larger is stored.

use core_protocol::message::{
    CategoryScore, MAX_BOX_TEXT, MAX_CATEGORIES, MAX_LABEL, MAX_MESSAGE, MAX_PATH, MAX_TEXT_BOXES,
    MAX_WORK_TEXT, TextBox,
};
use serde::{Deserialize, Serialize};

use crate::search::TextOf;

/// Numbers in one vector, at most.
pub const MAX_VECTOR: usize = 4096;
/// Vectors of one image, at most.
pub const MAX_VECTORS: usize = 64;

/// A kind of work done on an image.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Task {
    Ocr,
    Tag,
    Faces,
    /// Reading a document: a file has this in the place of `Ocr`.
    Text,
}

impl Task {
    /// The kinds of work every file has.
    pub const ALL: [Task; 3] = [Task::Ocr, Task::Tag, Task::Faces];

    pub(crate) fn number(self) -> u8 {
        match self {
            Task::Ocr => 0,
            Task::Tag => 1,
            Task::Faces => 2,
            Task::Text => 3,
        }
    }

    /// Where its work is in [`FileRecord::work`].
    fn place(self) -> usize {
        match self {
            Task::Ocr | Task::Text => 0,
            Task::Tag => 1,
            Task::Faces => 2,
        }
    }
}

/// An image as the index gave it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub path: String,
    pub size: u64,
    /// Seconds since 1970.
    pub modified: i64,
}

/// The text read from an image.
#[derive(Debug, Clone, PartialEq)]
pub struct TextRecord {
    pub model: String,
    pub text: String,
    /// The lines of a picture and where they are.
    pub boxes: Vec<Line>,
}

/// A line of text and where it sits in the picture: shares of the
/// picture's width and height, 0 to 1.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub text: String,
}

impl From<TextBox> for Line {
    fn from(b: TextBox) -> Self {
        Self {
            x: b.x,
            y: b.y,
            width: b.width,
            height: b.height,
            text: b.text,
        }
    }
}

/// The categories and the description of an image. No plugin of CenterSearch makes them.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct TagRecord {
    pub model: String,
    pub categories: Vec<CategoryScore>,
    pub description: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum VectorKind {
    Image,
    Face,
}

/// A part of an image; position and size are shares of its width and
/// height, 0 to 1.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Numbers by which images, or faces, are compared. No plugin of
/// CenterSearch makes them.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct VectorRecord {
    pub kind: VectorKind,
    pub model: String,
    pub numbers: Vec<f32>,
    /// Where the face is; nothing for a whole image.
    pub area: Option<Area>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkState {
    Waiting,
    Done,
    Failed,
    Skipped,
    /// The system does not let the file be opened.
    NoAccess,
    /// The file is not on the disk.
    OnlineOnly,
}

impl WorkState {
    pub const ALL: [WorkState; 6] = [
        WorkState::Waiting,
        WorkState::Done,
        WorkState::Failed,
        WorkState::Skipped,
        WorkState::NoAccess,
        WorkState::OnlineOnly,
    ];

    pub(crate) fn number(self) -> u8 {
        match self {
            WorkState::Waiting => 0,
            WorkState::Done => 1,
            WorkState::Failed => 2,
            WorkState::Skipped => 3,
            WorkState::NoAccess => 4,
            WorkState::OnlineOnly => 5,
        }
    }
}

/// Where one kind of work stands for one image.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub state: WorkState,
    pub tries: u32,
    /// The model that did it, once done.
    pub model: String,
    /// Why it failed.
    pub reason: String,
}

impl Work {
    pub fn waiting() -> Self {
        Self {
            state: WorkState::Waiting,
            tries: 0,
            model: String::new(),
            reason: String::new(),
        }
    }
}

/// What is kept of a file beside its text.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileRecord {
    pub image: Image,
    /// In `Task::ALL`'s order; nothing is work that waits and never was
    /// begun.
    pub work: [Option<Work>; 3],
    /// It is read as a document ([`Task::Text`]), not by OCR.
    #[serde(skip)]
    pub documents: bool,
    /// The text that is stored was read as a document's.
    #[serde(skip)]
    pub text_of_document: bool,
    /// Only the first part of its text is stored.
    #[serde(skip)]
    pub cut: bool,
}

/// What a byte after the record says.
const DOCUMENTS: u8 = 1;
const CUT: u8 = 2;
const TEXT_OF_DOCUMENT: u8 = 4;

impl FileRecord {
    pub(crate) fn new(image: Image) -> Self {
        Self {
            image,
            work: Default::default(),
            documents: false,
            text_of_document: false,
            cut: false,
        }
    }

    pub(crate) fn to_bytes(&self) -> postcard::Result<Vec<u8>> {
        let mut out = postcard::to_stdvec(self)?;
        let marks = [
            (self.documents, DOCUMENTS),
            (self.cut, CUT),
            (self.text_of_document, TEXT_OF_DOCUMENT),
        ];
        let byte = marks.iter().filter(|(on, _)| *on).map(|(_, m)| m).sum();
        if byte != 0 {
            out.push(byte);
        }
        Ok(out)
    }

    pub(crate) fn of_bytes(bytes: &[u8]) -> Option<Self> {
        let (mut file, rest) = postcard::take_from_bytes::<Self>(bytes).ok()?;
        let byte = match rest {
            [] => 0,
            [byte] => *byte,
            _ => return None,
        };
        file.documents = byte & DOCUMENTS != 0;
        file.cut = byte & CUT != 0;
        file.text_of_document = byte & TEXT_OF_DOCUMENT != 0;
        Some(file)
    }

    pub(crate) fn is_pdf(&self) -> bool {
        let ending = self.image.path.rsplit_once('.').map(|(_, ending)| ending);
        ending.is_some_and(|ending| ending.eq_ignore_ascii_case("pdf"))
    }

    pub(crate) fn text_of(&self) -> TextOf {
        TextOf {
            ocr: !self.text_of_document,
            document: self.text_of_document || self.is_pdf(),
        }
    }

    /// The kind of work that reads its text.
    pub(crate) fn reading(&self) -> Task {
        if self.documents {
            Task::Text
        } else {
            Task::Ocr
        }
    }

    /// The kind of work as it is for this file. A document is not looked
    /// at as a picture.
    pub(crate) fn own(&self, task: Task) -> Option<Task> {
        match task {
            Task::Ocr | Task::Text => Some(self.reading()),
            other => (!self.documents).then_some(other),
        }
    }

    pub(crate) fn work(&self, task: Task) -> Work {
        let work = &self.work[task.place()];
        work.clone().unwrap_or_else(Work::waiting)
    }

    pub(crate) fn set_work(&mut self, task: Task, work: Work) {
        let work = (work != Work::waiting()).then_some(work);
        self.work[task.place()] = work;
    }
}

/// What a record is refused for.
pub type Refused = &'static str;

fn share(n: f32) -> bool {
    n.is_finite() && (0.0..=1.0).contains(&n)
}

fn model(name: &str) -> Result<(), Refused> {
    if name.is_empty() || name.len() > MAX_LABEL {
        return Err("the model's name");
    }
    Ok(())
}

impl Image {
    pub fn check(&self) -> Result<(), Refused> {
        if self.path.is_empty() || self.path.len() > MAX_PATH {
            return Err("the image's path");
        }
        Ok(())
    }
}

impl TextRecord {
    pub fn check(&self) -> Result<(), Refused> {
        model(&self.model)?;
        if self.text.len() > MAX_WORK_TEXT {
            return Err("the text");
        }
        if self.boxes.len() > MAX_TEXT_BOXES {
            return Err("the number of text boxes");
        }
        for b in &self.boxes {
            if b.text.len() > MAX_BOX_TEXT {
                return Err("a text box's text");
            }
            if ![b.x, b.y, b.width, b.height].into_iter().all(share) {
                return Err("a text box's numbers");
            }
        }
        Ok(())
    }
}

impl TagRecord {
    pub fn check(&self) -> Result<(), Refused> {
        model(&self.model)?;
        if self.categories.len() > MAX_CATEGORIES {
            return Err("the number of categories");
        }
        for c in &self.categories {
            if c.category.is_empty() || c.category.len() > MAX_LABEL {
                return Err("a category's name");
            }
            if !share(c.score) {
                return Err("a category's score");
            }
        }
        if self.description.len() > MAX_MESSAGE {
            return Err("the description");
        }
        Ok(())
    }
}

impl VectorRecord {
    pub fn check(&self) -> Result<(), Refused> {
        model(&self.model)?;
        if self.numbers.is_empty() || self.numbers.len() > MAX_VECTOR {
            return Err("the number of a vector's numbers");
        }
        if !self.numbers.iter().all(|n| n.is_finite()) {
            return Err("a vector's numbers");
        }
        match (self.kind, self.area) {
            (VectorKind::Image, None) => Ok(()),
            (VectorKind::Face, Some(a)) if [a.x, a.y, a.width, a.height].into_iter().all(share) => {
                Ok(())
            }
            _ => Err("a vector's place in the image"),
        }
    }
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod tests;
