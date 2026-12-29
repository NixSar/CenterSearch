//! The text in documents, as it is stored to be searched: what a reader
//! sees, without looks. Office, OpenDocument, RTF and EPUB files are read by
//! `anydoc`, PDF files by PDFium; web pages and text files here.

pub mod html;
pub mod model;
pub mod pdf;
pub mod text;

use std::panic::{AssertUnwindSafe, catch_unwind};

use anydoc::{ConvertError, Format};
use pictures::encoding;

use crate::text::Text;

/// The largest file that is read.
pub const MAX_FILE: u64 = 256 * 1024 * 1024;

/// Called at each page of a PDF: whether to give up, and that the reading
/// goes forward.
pub struct Asks<'a> {
    pub stop: &'a (dyn Fn() -> bool + Sync),
    pub step: &'a dyn Fn(),
}

/// The text of a file with this ending, up to `limit` bytes. The contents
/// tell what it is, whatever it is called. An error is for the user.
pub fn read(
    bytes: &[u8],
    ending: &str,
    limit: usize,
    library: &mut Option<pdf::Library>,
    asks: &Asks,
) -> Result<Text, String> {
    let known = guarded(|| Ok(Format::from_bytes(bytes)))?;
    match known {
        Some(Format::Pdf) => pdf::read(library, bytes, limit, asks),
        Some(format) => guarded(|| {
            let document = anydoc::to_document(bytes, format).map_err(|e| told(&e))?;
            let mut text = Text::new(limit);
            model::write(&document, &mut text);
            Ok(text)
        }),
        None => written(bytes, ending, limit),
    }
}

/// A web page or a text file.
fn written(bytes: &[u8], ending: &str, limit: usize) -> Result<Text, String> {
    let begins = bytes.trim_ascii_start();
    let page = matches!(ending, "htm" | "html" | "xhtml" | "xht")
        // Programs save pages under the names of their documents.
        || (matches!(ending, "doc" | "xls" | "ppt") && begins.starts_with(b"<"));
    // A character is two bytes at most in the widest encoding of text files
    // that has more bytes than UTF-8. Of a page much is no text.
    let most = if page { bytes.len() } else { limit * 2 + 4 };
    let cut = bytes.len() > most;
    let bytes = &bytes[..bytes.len().min(most)];
    let not_text = || {
        if is_office(ending) {
            DAMAGED.to_owned()
        } else {
            "The file contains no text.".to_owned()
        }
    };
    let mut text = Text::new(limit);
    if page {
        html::write(&html::decode(bytes).ok_or_else(not_text)?, &mut text);
    } else {
        text.lines(&encoding::decode(bytes, cut).ok_or_else(not_text)?);
        text.cut |= cut;
    }
    Ok(text)
}

fn is_office(ending: &str) -> bool {
    !matches!(ending, "csv") && Format::from_extension(ending).is_some()
}

const DAMAGED: &str = "The document is damaged or could not be read.";

fn told(error: &ConvertError) -> String {
    match error {
        ConvertError::Encrypted => "The document needs a password.",
        ConvertError::ResourceLimit { .. } => "The document is too large.",
        _ => DAMAGED,
    }
    .into()
}

/// A damaged document may meet a fault in a library: that ends its reading,
/// not the program.
fn guarded<T>(read: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(read)).unwrap_or_else(|_| Err(DAMAGED.into()))
}

#[cfg(test)]
mod tests;
