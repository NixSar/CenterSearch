//! A Markdown file as the window draws it: blocks from top to bottom, none
//! inside another.

use serde::{Deserialize, Serialize};

/// A block holds this much text and this many spans at most, and a document
/// this many blocks, so that the window draws it without waiting.
pub const MAX_TEXT: usize = 8000;
pub const MAX_SPANS: usize = 400;
pub const MAX_BLOCKS: usize = 100_000;
/// A table with more columns is not drawn as one.
pub const MAX_COLUMNS: usize = 20;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    /// The web and mail addresses, named by their place in here.
    pub links: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Block {
    pub kind: Kind,
    /// How many lists it is in, and how many quotes.
    pub lists: u8,
    pub quotes: u8,
    /// Before the first block of a list's item: a dot, a number or a box.
    pub marker: String,
    pub spans: Vec<Span>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub enum Kind {
    #[default]
    Text,
    /// 1 the largest, 6 the smallest.
    Heading(u8),
    Code,
    Rule,
    /// One row of a table of that many columns.
    Row {
        head: bool,
        columns: u32,
        cells: Vec<Vec<Span>>,
    },
}

/// A run of text in one look.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct Span {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub struck: bool,
    pub code: bool,
    pub link: Option<u32>,
}

impl Document {
    /// Whether it keeps to the limits above.
    pub fn fits(&self) -> bool {
        self.blocks.len() <= MAX_BLOCKS && self.blocks.iter().all(Block::fits)
    }
}

impl Block {
    /// Its texts, each of spans: a paragraph's, or those of a row's cells.
    pub fn texts(&self) -> impl Iterator<Item = &[Span]> {
        let (own, cells): (Option<&[Span]>, &[Vec<Span>]) = match &self.kind {
            Kind::Row { cells, .. } => (None, cells),
            _ => (Some(&self.spans), &[]),
        };
        own.into_iter().chain(cells.iter().map(Vec::as_slice))
    }

    pub fn fits(&self) -> bool {
        const MARKER: usize = 32;
        let cells = match &self.kind {
            Kind::Row { columns, cells, .. } => {
                if *columns as usize > MAX_COLUMNS || cells.len() > MAX_COLUMNS {
                    return false;
                }
                cells.as_slice()
            }
            _ => &[],
        };
        let spans = || self.spans.iter().chain(cells.iter().flatten());
        self.marker.len() <= MARKER
            && spans().count() <= MAX_SPANS
            && spans().map(|s| s.text.len()).sum::<usize>() <= MAX_TEXT
    }
}

impl Span {
    /// Its look without its text.
    pub fn look(&self) -> Self {
        Self {
            text: String::new(),
            bold: self.bold,
            italic: self.italic,
            struck: self.struck,
            code: self.code,
            link: self.link,
        }
    }
}

/// An address is opened when a browser or a mail program is what opens it;
/// never a file.
pub fn may_open(link: &str) -> bool {
    const LONGEST: usize = 2048;
    let start = |with: &str| {
        link.get(..with.len())
            .is_some_and(|s| s.eq_ignore_ascii_case(with))
    };
    (start("https://") || start("http://") || start("mailto:"))
        && link.len() <= LONGEST
        && !link.chars().any(|c| c.is_control() || c.is_whitespace())
}
