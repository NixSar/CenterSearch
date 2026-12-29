//! The text PDF files have. Scanned pages have none: OCR reads those.

pub use pictures::pdf::Library;
use pictures::pdf::{MAX_PAGES, clean, open_error};

use crate::Asks;
use crate::text::Text;

/// The text of a PDF, page by page. A page that cannot be read is passed
/// over. `library` is loaded when the first PDF comes.
pub fn read(
    library: &mut Option<Library>,
    bytes: &[u8],
    limit: usize,
    asks: &Asks,
) -> Result<Text, String> {
    let library = match library {
        Some(library) => library,
        None => library.insert(Library::beside_the_program()?),
    };
    let document = library
        .0
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|error| open_error(&error))?;
    let mut text = Text::new(limit);
    let (mut read, mut unread) = (0, 0);
    let pages = document.pages();
    let more = usize::try_from(pages.len()).is_ok_and(|pages| pages > MAX_PAGES);
    for number in (0..pages.len()).take(MAX_PAGES) {
        if (asks.stop)() {
            return Err("Stopped.".into());
        }
        if text.cut {
            break;
        }
        (asks.step)();
        match pages.get(number).and_then(|page| Ok(page.text()?.all())) {
            Ok(page) => {
                read += 1;
                let page = clean(&page);
                let page = page.trim();
                if !page.is_empty() {
                    text.end_line();
                    text.add(page);
                }
            }
            Err(_) => unread += 1,
        }
    }
    if read == 0 && unread > 0 {
        return Err("No page of the PDF could be read.".into());
    }
    text.cut |= more;
    Ok(text)
}
