//! PDF pages: the PDFium library, a page's own text and its size.

use std::path::Path;

use pdfium_render::prelude::*;

/// How finely a page without text is drawn, in dots per inch.
const DPI: f32 = 200.0;
/// The longest side a drawn page may have, in pixels.
const MAX_PAGE_SIDE: f32 = 10_000.0;
/// A page with at least this many characters of its own is not drawn.
const MIN_TEXT: usize = 16;
/// The most pages of one document whose text is read.
pub const MAX_PAGES: usize = 2000;

/// The PDFium library, loaded.
pub struct Library(pub Pdfium);

impl Library {
    /// Loads the library's file from `folder`.
    pub fn at(folder: &Path) -> Result<Library, String> {
        let file = Pdfium::pdfium_platform_library_name_at_path(folder);
        let bindings = Pdfium::bind_to_library(file)
            .map_err(|_| "The PDF library could not be loaded. Install CenterSearch again.")?;
        Ok(Library(Pdfium::new(bindings)))
    }

    /// Loads the library's file from the folder the running program is in.
    pub fn beside_the_program() -> Result<Library, String> {
        let program = std::env::current_exe().map_err(|_| "The program's folder was not found.")?;
        Library::at(program.parent().unwrap_or(Path::new(".")))
    }
}

/// Whether a page's own text is enough to take it without drawing the page.
pub fn has_text(text: &str) -> bool {
    text.chars()
        .filter(|c| !c.is_whitespace())
        .take(MIN_TEXT)
        .count()
        >= MIN_TEXT
}

/// A page's own text without the control characters PDFium leaves in it.
pub fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || *c == '\t' || !c.is_control())
        .collect()
}

/// The size in pixels at which a page of this size in points (72 to the
/// inch) is drawn; none for a page without a size.
pub fn pixels(width: f32, height: f32) -> Option<(i32, i32)> {
    if !(width.is_finite() && height.is_finite()) || width < 1.0 || height < 1.0 {
        return None;
    }
    let scale = (DPI / 72.0).min(MAX_PAGE_SIDE / width.max(height));
    let side = |points: f32| (points * scale).round().max(1.0) as i32;
    Some((side(width), side(height)))
}

/// Why a PDF could not be opened, for the user.
pub fn open_error(error: &PdfiumError) -> String {
    match error {
        PdfiumError::PdfiumLibraryInternalError(PdfiumInternalError::PasswordError) => {
            "The PDF needs a password."
        }
        _ => "The PDF is damaged or could not be read.",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_with_text_of_its_own_is_not_drawn() {
        assert!(has_text("Invoice number 2048"));
        assert!(has_text("一二三四五六七八九十一二三四五六"));
        assert!(!has_text("Page 3"));
        assert!(!has_text("a b c d e f g h \n\n \t i j k l m n o"));
        assert!(!has_text(""));
    }

    #[test]
    fn a_page_is_drawn_at_200_dots_per_inch_and_never_too_large() {
        // A4 is 595 by 842 points.
        assert_eq!(pixels(595.0, 842.0), Some((1653, 2339)));
        let (width, height) = pixels(14_400.0, 7_200.0).unwrap();
        assert_eq!((width, height), (10_000, 5_000));
        assert_eq!(pixels(0.0, 842.0), None);
        assert_eq!(pixels(f32::NAN, 842.0), None);
    }

    #[test]
    fn control_characters_are_taken_out_of_a_pages_text() {
        assert_eq!(clean("a\r\nb\u{2}c\td"), "a\nbc\td");
    }
}
