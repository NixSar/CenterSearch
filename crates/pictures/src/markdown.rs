//! Markdown to the blocks the window draws.

use preview::markdown::{Block, Document, Kind, MAX_SPANS, MAX_TEXT, Span, may_open};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};

#[derive(Default)]
struct Making {
    document: Document,
    spans: Vec<Span>,
    marker: String,
    /// The number of the next item, or none in a list with dots.
    lists: Vec<Option<u64>>,
    quotes: usize,
    bold: usize,
    italic: usize,
    struck: usize,
    /// The addresses around the text; `None` for one that is not opened.
    links: Vec<Option<u32>>,
    heading: Option<u8>,
    code: Option<String>,
    html: Option<String>,
    /// In an image's description; `true` until some of it came.
    image: Option<bool>,
    columns: u32,
    cells: Vec<Vec<Span>>,
}

/// The file's text as blocks.
pub fn blocks(text: &str) -> Document {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut making = Making::default();
    for event in Parser::new_ext(text, options) {
        making.take(event);
    }
    making.flush();
    making.document
}

/// HTML without its tags and comments.
fn without_tags(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let end = if rest.starts_with("<!--") { "-->" } else { ">" };
        rest = rest.find(end).map_or("", |to| &rest[to + end.len()..]);
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The longest start of `text` of at most `most` bytes that ends between
/// two letters.
fn head(text: &str, most: usize) -> usize {
    (0..=most.min(text.len()))
        .rev()
        .find(|at| text.is_char_boundary(*at))
        .unwrap_or(0)
}

impl Making {
    fn take(&mut self, event: Event<'_>) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(text) => match (&mut self.code, &mut self.html) {
                (Some(code), _) => code.push_str(&text),
                (None, Some(html)) => html.push_str(&text),
                (None, None) => self.text(&text, false),
            },
            Event::Code(text) => self.text(&text, true),
            Event::Html(html) => {
                self.html.get_or_insert_default().push_str(&html);
            }
            Event::InlineHtml(tag) => {
                if tag.to_ascii_lowercase().starts_with("<br") {
                    self.text("\n", false);
                }
            }
            Event::SoftBreak => self.text(" ", false),
            Event::HardBreak => self.text("\n", false),
            Event::Rule => {
                self.flush();
                self.push(Kind::Rule, Vec::new());
            }
            Event::TaskListMarker(done) => {
                self.marker = if done { "☑" } else { "☐" }.into();
            }
            _ => {}
        }
    }

    fn start(&mut self, tag: Tag<'_>) {
        match tag {
            Tag::Emphasis => self.italic += 1,
            Tag::Strong => self.bold += 1,
            Tag::Strikethrough => self.struck += 1,
            Tag::Link { dest_url, .. } => {
                let link = may_open(&dest_url).then(|| {
                    self.document.links.push(dest_url.into_string());
                    self.document.links.len() as u32 - 1
                });
                self.links.push(link);
            }
            Tag::Image { .. } => {
                self.text("[Image", false);
                self.image = Some(true);
            }
            Tag::TableCell => {}
            Tag::Paragraph => self.next_text(),
            Tag::Table(columns) => {
                self.next_text();
                self.columns = columns.len() as u32;
            }
            Tag::TableHead | Tag::TableRow => self.cells.clear(),
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush();
                self.marker = match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}.");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => "•".into(),
                };
            }
            Tag::BlockQuote(_) => {
                self.next_text();
                self.quotes += 1;
            }
            Tag::Heading { level, .. } => {
                self.next_text();
                self.heading = Some(match level {
                    HeadingLevel::H1 => 1,
                    HeadingLevel::H2 => 2,
                    HeadingLevel::H3 => 3,
                    HeadingLevel::H4 => 4,
                    HeadingLevel::H5 => 5,
                    HeadingLevel::H6 => 6,
                });
            }
            Tag::CodeBlock(CodeBlockKind::Fenced(_) | CodeBlockKind::Indented) => {
                self.next_text();
                self.code = Some(String::new());
            }
            Tag::HtmlBlock => {
                self.next_text();
                self.html = Some(String::new());
            }
            _ => self.flush(),
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Emphasis => self.italic = self.italic.saturating_sub(1),
            TagEnd::Strong => self.bold = self.bold.saturating_sub(1),
            TagEnd::Strikethrough => self.struck = self.struck.saturating_sub(1),
            TagEnd::Link => {
                self.links.pop();
            }
            TagEnd::Image => {
                self.image = None;
                self.text("]", false);
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.spans);
                self.cells.push(cell);
            }
            TagEnd::TableHead | TagEnd::TableRow => {
                let row = Kind::Row {
                    head: tag == TagEnd::TableHead,
                    columns: self.columns,
                    cells: std::mem::take(&mut self.cells),
                };
                self.push_row(row);
            }
            TagEnd::List(_) => {
                self.flush();
                self.lists.pop();
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                self.quotes = self.quotes.saturating_sub(1);
            }
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
            }
            TagEnd::CodeBlock => {
                let code = self.code.take().unwrap_or_default();
                self.push_code(code.strip_suffix('\n').unwrap_or(&code));
            }
            TagEnd::HtmlBlock => {
                let html = self.html.take().unwrap_or_default();
                self.text(&without_tags(&html), false);
                self.flush();
            }
            _ => self.flush(),
        }
    }

    fn text(&mut self, text: &str, code: bool) {
        if text.is_empty() {
            return;
        }
        if self.image == Some(true) {
            self.image = Some(false);
            self.text(": ", false);
        }
        let look = Span {
            text: String::new(),
            bold: self.bold > 0,
            italic: self.italic > 0,
            struck: self.struck > 0,
            code,
            link: self.links.last().copied().flatten(),
        };
        if let Some(last) = self.spans.last_mut()
            && last.look() == look
        {
            last.text.push_str(text);
            return;
        }
        self.spans.push(Span {
            text: text.to_owned(),
            ..look
        });
    }

    /// Ends the text being made. An item's marker without any stays, for
    /// what comes next in the item.
    fn next_text(&mut self) {
        if !self.spans.is_empty() {
            self.flush();
        }
    }

    /// A table's row; one that is too wide or too long as plain text.
    fn push_row(&mut self, kind: Kind) {
        let row = Block {
            kind,
            ..Block::default()
        };
        if row.fits() {
            self.push(row.kind, Vec::new());
        } else if let Kind::Row { cells, .. } = row.kind {
            let text = |cell: &Vec<Span>| cell.iter().map(|s| s.text.as_str()).collect::<String>();
            let cells: Vec<String> = cells.iter().map(text).collect();
            self.push_code(&cells.join(" | "));
        }
    }

    /// Ends the block being made, if there is one.
    fn flush(&mut self) {
        let spans = std::mem::take(&mut self.spans);
        if spans.is_empty() && self.marker.is_empty() {
            return;
        }
        let kind = self.heading.map_or(Kind::Text, Kind::Heading);
        for part in parted(spans) {
            self.push(kind.clone(), part);
        }
    }

    fn push(&mut self, kind: Kind, spans: Vec<Span>) {
        self.document.blocks.push(Block {
            kind,
            lists: self.lists.len().min(12) as u8,
            quotes: self.quotes.min(12) as u8,
            marker: std::mem::take(&mut self.marker),
            spans,
        });
    }

    /// Code, cut between lines, or in one that is too long.
    fn push_code(&mut self, mut code: &str) {
        loop {
            let mut at = head(code, MAX_TEXT);
            let mut next = at;
            if at < code.len()
                && let Some(line) = code[..at].rfind('\n')
            {
                (at, next) = (line, line + 1);
            }
            let text = code[..at].to_owned();
            let span = Span {
                text,
                code: true,
                ..Span::default()
            };
            self.push(Kind::Code, vec![span]);
            code = &code[next..];
            if code.is_empty() {
                return;
            }
        }
    }
}

/// The spans in blocks of [`MAX_TEXT`] bytes and [`MAX_SPANS`] spans.
fn parted(spans: Vec<Span>) -> Vec<Vec<Span>> {
    let mut parts = vec![Vec::new()];
    let mut left = MAX_TEXT;
    for span in spans {
        let mut text = span.text.as_str();
        while !text.is_empty() {
            let last = parts.len() - 1;
            let at = head(text, left);
            if at == 0 || parts[last].len() == MAX_SPANS {
                parts.push(Vec::new());
                left = MAX_TEXT;
                continue;
            }
            parts[last].push(Span {
                text: text[..at].to_owned(),
                ..span.look()
            });
            left -= at;
            text = &text[at..];
        }
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each block's marker and text, with its kind.
    fn read(text: &str) -> Vec<(Kind, String)> {
        let blocks = blocks(text).blocks.into_iter();
        blocks
            .map(|b| {
                let text: String = b.spans.iter().map(|s| s.text.as_str()).collect();
                (b.kind, format!("{}{text}", b.marker))
            })
            .collect()
    }

    #[test]
    fn headings_text_and_lists_are_blocks_in_order() {
        let text = "# Title\n\nFirst line\nsecond **crucial** line.\n\n- a\n- b\n  1. c\n  2. d\n- [x] e\n\n---\n";
        assert_eq!(
            read(text),
            [
                (Kind::Heading(1), "Title".into()),
                (Kind::Text, "First line second crucial line.".into()),
                (Kind::Text, "•a".into()),
                (Kind::Text, "•b".into()),
                (Kind::Text, "1.c".into()),
                (Kind::Text, "2.d".into()),
                (Kind::Text, "☑e".into()),
                (Kind::Rule, String::new()),
            ]
        );
        let made = blocks(text).blocks;
        assert_eq!((made[3].lists, made[4].lists), (1, 2));
        assert!(made[1].spans[1].bold && !made[1].spans[0].bold);
    }

    #[test]
    fn an_items_marker_stands_before_its_text_in_a_loose_list_too() {
        assert_eq!(
            read("- a\n\n  more\n\n- [x] b\n\n- # c\n\n- ```\n  d\n  ```\n\n-\n"),
            [
                (Kind::Text, "•a".into()),
                (Kind::Text, "more".into()),
                (Kind::Text, "☑b".into()),
                (Kind::Heading(1), "•c".into()),
                (Kind::Code, "•d".into()),
                (Kind::Text, "•".into()),
            ]
        );
    }

    #[test]
    fn a_table_too_wide_or_too_long_is_plain_text() {
        let wide = |n: usize| {
            let row = |cell: &str| format!("|{}\n", format!("{cell}|").repeat(n));
            format!("{}{}{}", row("a"), row("---"), row("b"))
        };
        assert!(matches!(blocks(&wide(20)).blocks[1].kind, Kind::Row { .. }));
        let made = blocks(&wide(3000));
        assert!(made.fits() && made.blocks.iter().all(|b| b.kind == Kind::Code));
        assert!(made.blocks[0].spans[0].text.starts_with("a | a | a"));
        let made = blocks(&format!("|a|\n|-|\n|{}|\n", "x ".repeat(50_000)));
        assert!(made.fits() && made.blocks.len() > 10);
    }

    #[test]
    fn only_web_and_mail_addresses_are_links() {
        let made = blocks(
            "[a](https://example.org/x) [b](file:///C:/x.exe) [c](other.md) \
             [d](mailto:a@example.org) [e](javascript:x) [f](HTTP://example.org)",
        );
        assert_eq!(
            made.links,
            [
                "https://example.org/x",
                "mailto:a@example.org",
                "HTTP://example.org"
            ]
        );
        let spans = &made.blocks[0].spans;
        assert_eq!((spans[0].text.as_str(), spans[0].link), ("a", Some(0)));
        assert!(
            spans
                .iter()
                .any(|s| s.text.contains('b') && s.link.is_none())
        );
    }

    #[test]
    fn an_image_is_its_description_and_html_loses_its_tags() {
        assert_eq!(
            read(
                "![A cat](cat.png) and ![](b.png)\n\n<p align=\"center\"><b>Hello</b><!-- x --></p>\n\na<br>b <i>c</i>"
            ),
            [
                (Kind::Text, "[Image: A cat] and [Image]".into()),
                (Kind::Text, "Hello".into()),
                (Kind::Text, "a\nb c".into()),
            ]
        );
    }

    #[test]
    fn a_table_is_a_block_for_each_row() {
        let made = blocks("| a | b |\n|---|---|\n| **c** | d |\n").blocks;
        let Kind::Row {
            head: true,
            columns: 2,
            cells,
        } = &made[0].kind
        else {
            panic!("{:?}", made[0]);
        };
        assert_eq!(cells[1][0].text, "b");
        let Kind::Row {
            head: false, cells, ..
        } = &made[1].kind
        else {
            panic!("{:?}", made[1]);
        };
        assert!(cells[0][0].bold);
    }

    #[test]
    fn code_keeps_its_lines_and_long_blocks_are_cut() {
        assert_eq!(
            read("```rust\nfn a() {\n    b\n}\n```"),
            [(Kind::Code, "fn a() {\n    b\n}".into())]
        );
        let line = "tête ".repeat(100);
        let code = format!("```\n{}```", format!("{line}\n").repeat(100));
        let made = blocks(&code).blocks;
        assert!(made.len() > 5 && made.iter().all(|b| b.spans[0].text.len() <= MAX_TEXT));
        assert!(made.iter().all(|b| b.spans[0].text.starts_with("tête")));
        let long = "élève ".repeat(20_000);
        let made = blocks(&long).blocks;
        let size = |b: &Block| b.spans.iter().map(|s| s.text.len()).sum::<usize>();
        assert!(made.iter().all(|b| size(b) <= MAX_TEXT));
        assert_eq!(made.iter().map(size).sum::<usize>(), long.trim_end().len());
        assert_eq!(read(""), []);
    }
}
