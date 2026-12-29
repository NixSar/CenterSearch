//! A PDF for the preview pane: its pages drawn, and the pages that hold
//! what was looked for.

use std::sync::mpsc::TryRecvError;

use core_protocol::message::{MAX_MARKS, MAX_PREVIEW_PAGES, Mark, MarkTerm};
use image::RgbImage;
use pdfium_render::prelude::*;
use pictures::pdf::{Library, clean, has_text, open_error, pixels};
use preview::text::places;
use preview::{Ask, Page, Told};

use crate::{Asks, Bytes, bmp, fit, show, tell};

const NOT_DRAWN: &str = "The page could not be drawn.";

/// The way through the pages for what is looked for.
#[derive(Default)]
struct Search {
    terms: Vec<MarkTerm>,
    /// The parts of the stored text that hold it, and how many it has.
    parts: Vec<u32>,
    of: u32,
    /// The next page to look at, while there is one.
    next: Option<u32>,
    /// The part of the stored text that page begins.
    part: u32,
    /// Parts of pages with text of their own that hold it.
    own: usize,
    found: Vec<u32>,
    /// Scanned pages, each with the part it made.
    scanned: Vec<(u32, u32)>,
}

/// What a page is to the search.
#[derive(Debug, PartialEq, Eq)]
enum Made {
    /// Parts with its own text, and how many of them hold what is looked
    /// for.
    Own { parts: u32, hold: usize },
    /// A scanned page: its text is not in the file.
    Scan,
    /// Nothing is on it.
    Nothing,
}

/// What a page with this text of its own made of the stored text. Parts are
/// apart by a blank row, as pages are; a page with a blank row of its own
/// made more than one.
fn made(own: &str, empty: bool, terms: &[MarkTerm]) -> Made {
    if has_text(own) {
        let parts = own.trim().split("\n\n");
        Made::Own {
            parts: parts.clone().count() as u32,
            hold: parts.filter(|part| !places(part, terms).is_empty()).count(),
        }
    } else if empty {
        Made::Nothing
    } else {
        Made::Scan
    }
}

impl Search {
    /// Scanned pages that may hold a match. A scan without any text made no
    /// part, so the count can be ahead: then every one from the first on.
    fn scans(&self) -> Vec<u32> {
        let done = self.next.is_none();
        if done && self.own >= self.parts.len() {
            return Vec::new();
        }
        let ahead = done && self.part != self.of;
        let first = self.parts.iter().min().copied().unwrap_or(u32::MAX);
        self.scanned
            .iter()
            .filter(|(_, part)| self.parts.contains(part) || ahead && *part >= first)
            .map(|(page, _)| *page)
            .take(MAX_PREVIEW_PAGES)
            .collect()
    }

    fn first(&self) -> Option<u32> {
        let scan = self.scans().first().copied();
        self.found.first().copied().into_iter().chain(scan).min()
    }

    /// Looks at the next page and tells when it is one to go to, and when
    /// it was the last.
    fn step(&mut self, document: &PdfDocument, pages: u32) {
        let Some(number) = self.next else { return };
        self.next = (number + 1 < pages).then_some(number + 1);
        let mut to_go = false;
        if let Ok(page) = page(document, number) {
            let own = page
                .text()
                .map(|text| clean(&text.all()))
                .unwrap_or_default();
            match made(&own, page.objects().is_empty(), &self.terms) {
                Made::Own { parts, hold } => {
                    self.part = self.part.saturating_add(parts);
                    self.own += hold;
                    // Also a match across a blank row of the page.
                    if self.found.len() < MAX_PREVIEW_PAGES && !places(&own, &self.terms).is_empty()
                    {
                        self.found.push(number);
                        to_go = true;
                    }
                }
                Made::Scan => {
                    self.scanned.push((number, self.part));
                    to_go = self.parts.contains(&self.part);
                    self.part = self.part.saturating_add(1);
                }
                Made::Nothing => {}
            }
        }
        if to_go || self.next.is_none() {
            let told = Told::Found {
                found: self.found.clone(),
                scans: self.scans(),
                done: self.next.is_none(),
            };
            tell(&told, &[]);
        }
    }
}

fn page<'a>(document: &'a PdfDocument, number: u32) -> Result<PdfPage<'a>, String> {
    let number = number.try_into().map_err(|_| NOT_DRAWN)?;
    document.pages().get(number).map_err(|_| NOT_DRAWN.into())
}

fn drawn(page: &PdfPage, config: &PdfRenderConfig) -> Result<RgbImage, String> {
    page.render_with_config(config)
        .and_then(|drawn| drawn.as_image())
        .map(|picture| picture.into_rgb8())
        .map_err(|_| NOT_DRAWN.into())
}

/// The places on the page of what is looked for: one for each row of
/// letters.
fn marks(
    page: &PdfPage,
    terms: &[MarkTerm],
    config: &PdfRenderConfig,
    size: (i32, i32),
) -> Vec<Mark> {
    if terms.is_empty() {
        return Vec::new();
    }
    let Ok(own) = page.text() else {
        return Vec::new();
    };
    let chars = own.chars();
    let mut text = String::new();
    // For each byte of the text, the letter it is of.
    let mut letters: Vec<usize> = Vec::new();
    for (i, c) in chars.iter().enumerate() {
        let c = c
            .unicode_char()
            .filter(|c| c.is_whitespace() || !c.is_control());
        text.push(c.unwrap_or(' '));
        letters.resize(text.len(), i);
    }
    let all: Vec<_> = chars.iter().collect();
    let place = |i: usize| -> Option<Mark> {
        let bounds = all.get(i)?.loose_bounds().ok()?;
        let at = |x, y| page.points_to_pixels(x, y, config).ok();
        let (x1, y1) = at(bounds.left(), bounds.top())?;
        let (x2, y2) = at(bounds.right(), bounds.bottom())?;
        share((x1, y1), (x2, y2), size)
    };
    let mut marks: Vec<Mark> = Vec::new();
    for (start, end) in places(&text, terms) {
        let mut row: Option<Mark> = None;
        for i in letters[start]..=letters[end - 1] {
            let Some(next) = place(i).filter(|m| m.width > 0.0 && m.height > 0.0) else {
                continue;
            };
            row = match row {
                Some(so_far) if same_row(&so_far, &next) => Some(both(&so_far, &next)),
                Some(so_far) => {
                    marks.push(so_far);
                    Some(next)
                }
                None => Some(next),
            };
        }
        marks.extend(row);
        if marks.len() >= MAX_MARKS {
            marks.truncate(MAX_MARKS);
            break;
        }
    }
    marks
}

/// Two corners in pixels as a place on the page.
fn share(a: (i32, i32), b: (i32, i32), size: (i32, i32)) -> Option<Mark> {
    if size.0 <= 0 || size.1 <= 0 {
        return None;
    }
    let part = |v: i32, whole: i32| (v as f32 / whole as f32).clamp(0.0, 1.0);
    let (x1, x2) = (part(a.0.min(b.0), size.0), part(a.0.max(b.0), size.0));
    let (y1, y2) = (part(a.1.min(b.1), size.1), part(a.1.max(b.1), size.1));
    Some(Mark {
        x: x1,
        y: y1,
        width: x2 - x1,
        height: y2 - y1,
    })
}

/// Whether the letter goes on in the row: beside it, or below it in text
/// that runs down the page.
fn same_row(row: &Mark, next: &Mark) -> bool {
    let over = |a: f32, a_len: f32, b: f32, b_len: f32| {
        let common = (a + a_len).min(b + b_len) - a.max(b);
        common > 0.5 * a_len.min(b_len)
    };
    let gap = |a: f32, a_len: f32, b: f32, b_len: f32| b.max(a) - (a + a_len).min(b + b_len);
    let beside = over(row.y, row.height, next.y, next.height)
        && gap(row.x, row.width, next.x, next.width) < 0.1;
    let below = over(row.x, row.width, next.x, next.width)
        && gap(row.y, row.height, next.y, next.height) < 0.5 * next.height.min(next.width);
    beside || below
}

fn both(a: &Mark, b: &Mark) -> Mark {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    Mark {
        x,
        y,
        width: (a.x + a.width).max(b.x + b.width) - x,
        height: (a.y + a.height).max(b.y + b.height) - y,
    }
}

/// Draws a page to fit the room.
fn draw(
    document: &PdfDocument,
    number: u32,
    room: (u32, u32),
    terms: &[MarkTerm],
    as_jpeg: bool,
) -> Result<(), String> {
    let page = page(document, number)?;
    // A page has no pixels of its own: it fills the room.
    let (wide, high) = (page.width().value, page.height().value);
    if !(wide.is_finite() && high.is_finite() && wide > 0.0 && high > 0.0) {
        return Err(NOT_DRAWN.into());
    }
    let large = 100_000.0 / wide.max(high);
    let (w, h) = fit((wide * large) as u32, (high * large) as u32, room);
    let size = (
        i32::try_from(w).map_err(|_| NOT_DRAWN)?,
        i32::try_from(h).map_err(|_| NOT_DRAWN)?,
    );
    let config = PdfRenderConfig::new().set_target_size(size.0, size.1);
    let picture = drawn(&page, &config)?;
    show(
        number,
        &picture,
        marks(&page, terms, &config, size),
        as_jpeg,
    )
}

/// Serves one PDF until no more is asked.
pub fn run(file: Box<dyn Bytes>, asks: &Asks) -> Result<(), String> {
    let library = Library::beside_the_program()?;
    let document = library
        .0
        .load_pdf_from_reader(file, None)
        .map_err(|error| open_error(&error))?;
    let pages = u32::try_from(document.pages().len()).unwrap_or(0);
    if pages == 0 {
        return Err("The PDF has no pages.".into());
    }
    tell(&Told::Opened { pages }, &[]);
    let mut search = Search::default();
    // The first match was asked for and is not found yet.
    let mut waiting: Option<((u32, u32), bool)> = None;
    loop {
        // What is asked goes before the search.
        let ask = if search.next.is_some() {
            match asks.try_recv() {
                Ok(ask) => Some(ask.0),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        } else {
            match asks.recv() {
                Ok(ask) => Some(ask.0),
                Err(_) => return Ok(()),
            }
        };
        match ask {
            Some(Ask::Find {
                terms,
                parts,
                of,
                pages: look,
            }) => {
                search = Search {
                    terms,
                    parts,
                    of,
                    next: look.then_some(0),
                    ..Search::default()
                };
            }
            Some(Ask::Show {
                page,
                width,
                height,
                as_jpeg,
            }) => {
                let room = (width, height);
                match page {
                    Page::Number(n) => {
                        waiting = None;
                        draw(&document, n.min(pages - 1), room, &search.terms, as_jpeg)?;
                    }
                    Page::FirstMatch => waiting = Some((room, as_jpeg)),
                }
            }
            Some(Ask::ForReading { page: number }) => {
                let page = page(&document, number)?;
                let (w, h) = pixels(page.width().value, page.height().value).ok_or(NOT_DRAWN)?;
                let config = PdfRenderConfig::new().set_target_size(w, h);
                let picture = drawn(&page, &config)?;
                let told = Told::Picture {
                    page: number,
                    width: picture.width(),
                    height: picture.height(),
                    marks: Vec::new(),
                };
                tell(&told, &bmp(&picture)?);
            }
            Some(_) => {}
            None => search.step(&document, pages),
        }
        if let Some((room, as_jpeg)) = waiting
            && let Some(first) = search.first().or(search.next.is_none().then_some(0))
        {
            waiting = None;
            draw(&document, first, room, &search.terms, as_jpeg)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(text: &str) -> Vec<MarkTerm> {
        vec![MarkTerm {
            text: text.into(),
            case: false,
            accents: false,
        }]
    }

    #[test]
    fn a_page_makes_the_parts_its_text_has() {
        let terms = term("recu");
        let own = "First page of the document\n\nReçu de décembre";
        assert_eq!(made(own, false, &terms), Made::Own { parts: 2, hold: 1 });
        let other = "Second page without it";
        assert_eq!(made(other, false, &terms), Made::Own { parts: 1, hold: 0 });
        assert_eq!(made("", true, &terms), Made::Nothing);
        assert_eq!(made("7", false, &terms), Made::Scan);
    }

    #[test]
    fn letters_of_one_row_are_one_mark() {
        let at = |x, y| Mark {
            x,
            y,
            width: 0.01,
            height: 0.02,
        };
        assert!(same_row(&at(0.1, 0.1), &at(0.112, 0.101)));
        assert!(!same_row(&at(0.8, 0.1), &at(0.1, 0.125)));
        // Text that runs down the page.
        assert!(same_row(&at(0.1, 0.1), &at(0.1, 0.121)));
        let row = both(&at(0.1, 0.1), &at(0.2, 0.11));
        assert!((row.width - 0.11).abs() < 1e-6 && (row.height - 0.03).abs() < 1e-6);
    }

    #[test]
    fn a_place_is_a_share_of_the_page_whichever_way_it_is_turned() {
        let mark = share((50, 80), (10, 20), (100, 200)).unwrap();
        assert_eq!((mark.x, mark.y), (0.1, 0.1));
        assert!((mark.width - 0.4).abs() < 1e-6 && (mark.height - 0.3).abs() < 1e-6);
        let outside = share((-5, -5), (500, 500), (100, 100)).unwrap();
        assert_eq!((outside.width, outside.height), (1.0, 1.0));
    }
}
