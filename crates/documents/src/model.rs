//! A document as `anydoc` gives it to text: a line for each paragraph and
//! row, tabs between cells.

use anydoc::model::{Block, CellSlot, Document, Inline};

use crate::text::Text;

pub fn write(document: &Document, text: &mut Text) {
    blocks(&document.blocks, text);
    for note in &document.notes {
        blocks(&note.blocks, text);
    }
}

fn blocks(all: &[Block], text: &mut Text) {
    for block in all {
        if text.cut {
            return;
        }
        match block {
            Block::Heading { content, .. } => inlines(content, text),
            Block::Paragraph(content) => inlines(content, text),
            Block::List(list) => {
                for item in &list.items {
                    blocks(&item.blocks, text);
                }
            }
            Block::Table(table) => {
                for row in &table.grid {
                    for (n, slot) in row.iter().enumerate() {
                        if let CellSlot::Origin(cell) = slot {
                            cell_text(&cell.blocks, n > 0, text);
                        }
                    }
                    text.end_line();
                    if text.cut {
                        return;
                    }
                }
            }
            Block::BlockQuote(inner) => blocks(inner, text),
            Block::CodeBlock { text: code, .. } => text.lines(code),
            Block::Math(formula) => text.lines(formula),
            Block::Rule => {}
        }
        text.end_line();
    }
}

/// A cell of one paragraph stays on the line of its row.
fn cell_text(cell: &[Block], tab: bool, text: &mut Text) {
    if tab && !text.text.is_empty() && !text.text.ends_with(['\n', '\t']) {
        text.add("\t");
    }
    match cell {
        [Block::Paragraph(content)] => inlines(content, text),
        cell => blocks(cell, text),
    }
}

fn inlines(all: &[Inline], text: &mut Text) {
    for inline in all {
        match inline {
            Inline::Text { text: run, .. } => text.lines(run),
            Inline::Link { content, .. } => inlines(content, text),
            Inline::Image { alt, .. } => text.lines(alt),
            Inline::LineBreak => text.add("\n"),
            Inline::Math(formula) => text.lines(formula),
            Inline::Anchor(_) | Inline::NoteRef(_) | Inline::Checkbox(_) => {}
        }
    }
}
