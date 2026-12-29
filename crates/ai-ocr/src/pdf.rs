//! PDF documents, page by page: a page's own text is taken as it is, and
//! a page without text (a scan) is drawn and read like a picture.

use image::RgbImage;
use pdfium_render::prelude::*;
pub use pictures::pdf::{Library, MAX_PAGES, clean, has_text, open_error, pixels};

/// Adds a page's text to the document's, a blank row between pages, up to
/// `limit` bytes. False once the limit is reached.
pub fn add(text: &mut String, page: &str, limit: usize) -> bool {
    let page = page.trim();
    if page.is_empty() {
        return true;
    }
    let between = if text.is_empty() { "" } else { "\n\n" };
    let room = limit.saturating_sub(text.len() + between.len());
    if room == 0 {
        return false;
    }
    let mut end = page.len().min(room);
    while !page.is_char_boundary(end) {
        end -= 1;
    }
    text.push_str(between);
    text.push_str(&page[..end]);
    end == page.len()
}

/// The text of a PDF, and whether there is more than was read.
/// `read_picture` reads a drawn page; its error ends the work. `stop` is
/// asked at each page, and `step` is told of it. A page that cannot be read
/// is passed over. An error is for the user.
pub fn read(
    library: &Library,
    bytes: &[u8],
    limit: usize,
    stop: &dyn Fn() -> bool,
    step: &dyn Fn(),
    read_picture: &mut dyn FnMut(&RgbImage) -> Result<String, String>,
) -> Result<(String, bool), String> {
    let document = library
        .0
        .load_pdf_from_byte_slice(bytes, None)
        .map_err(|error| open_error(&error))?;
    let mut text = String::new();
    let (mut read, mut unread) = (0, 0);
    let pages = document.pages();
    let mut cut = usize::try_from(pages.len()).is_ok_and(|pages| pages > MAX_PAGES);
    for number in (0..pages.len()).take(MAX_PAGES) {
        if stop() {
            return Err("Stopped.".into());
        }
        step();
        let Ok(page) = pages.get(number) else {
            unread += 1;
            continue;
        };
        let own = page
            .text()
            .map(|text| clean(&text.all()))
            .unwrap_or_default();
        let found = if has_text(&own) {
            own
        } else if let Some((width, height)) = pixels(page.width().value, page.height().value) {
            let drawn = page
                .render_with_config(&PdfRenderConfig::new().set_target_size(width, height))
                .and_then(|drawn| drawn.as_image());
            let Ok(picture) = drawn else {
                unread += 1;
                // The little text it has, if any.
                add(&mut text, &own, limit);
                continue;
            };
            read_picture(&picture.into_rgb8())?
        } else {
            own
        };
        read += 1;
        if !add(&mut text, &found, limit) {
            cut = true;
            break;
        }
    }
    if read == 0 && unread > 0 {
        return Err("No page of the PDF could be read.".into());
    }
    Ok((text, cut))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_are_joined_with_a_blank_row_up_to_the_limit() {
        let mut text = String::new();
        assert!(add(&mut text, " one \r\n", 100));
        assert!(add(&mut text, "", 100));
        assert!(add(&mut text, "two", 100));
        assert_eq!(text, "one\n\ntwo");
        // Cut on a whole character.
        assert!(!add(&mut text, "žžž", 13));
        assert_eq!(text, "one\n\ntwo\n\nž");
        assert!(!add(&mut text, "more", 13));
        assert_eq!(text.len(), 12);
    }
}
