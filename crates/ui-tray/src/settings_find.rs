//! "Find a setting" on the Settings page: which options match the text
//! typed, and which of them is the current one. No drawing here: the page
//! names each option while it draws it, in page order.

/// What the page does with one option it draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Mark {
    /// The option matches the text: it gets the highlight.
    pub matched: bool,
    /// It is the match the page scrolls to.
    pub current: bool,
}

/// The text typed into "Find a setting" and the place among its matches.
/// Nothing of it is saved.
#[derive(Debug, Default)]
pub struct Finder {
    text: String,
    /// The text in lower case, empty when there is nothing to find.
    needle: String,
    /// The current match, counted in page order.
    current: usize,
    /// Matches met so far on the page being drawn.
    seen: usize,
    /// Matches on the page drawn last.
    count: usize,
    /// A page was drawn since the text changed.
    drawn: bool,
    /// The page scrolls to the current match when it draws it next.
    scroll: bool,
}

impl Finder {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// A new text: the first match becomes the current one and the page
    /// scrolls to it. An empty text clears every highlight.
    pub fn set_text(&mut self, text: &str) {
        if text == self.text {
            return;
        }
        self.text = text.to_owned();
        self.needle = text.trim().to_lowercase();
        self.current = 0;
        self.count = 0;
        self.drawn = false;
        self.scroll = !self.needle.is_empty();
    }

    /// Before the page's options are drawn.
    pub fn begin_page(&mut self) {
        self.seen = 0;
    }

    /// Whether a segment's title matches the text.
    pub fn segment(&self, title: &str) -> bool {
        !self.needle.is_empty() && title.to_lowercase().contains(&self.needle)
    }

    /// One option, by its segment's title and its own label, called in
    /// page order.
    pub fn option(&mut self, segment: &str, label: &str) -> Mark {
        if self.needle.is_empty() {
            return Mark::default();
        }
        if !label.to_lowercase().contains(&self.needle) && !self.segment(segment) {
            return Mark::default();
        }
        let current = self.seen == self.current;
        self.seen += 1;
        Mark {
            matched: true,
            current,
        }
    }

    /// After the page's options are drawn.
    pub fn end_page(&mut self) {
        self.count = self.seen;
        self.drawn = true;
        // A scroll no match took is over: a match that shows up later
        // does not move the page.
        self.scroll = false;
        if self.current >= self.count {
            self.current = 0;
        }
    }

    /// Enter: the next match becomes the current one, after the last the
    /// first again, and the page scrolls to it.
    pub fn next(&mut self) {
        if self.count == 0 {
            return;
        }
        self.current = (self.current + 1) % self.count;
        self.scroll = true;
    }

    /// The current match is on a page about to open: that page scrolls to
    /// it when it is drawn next.
    pub fn scroll_again(&mut self) {
        self.scroll = true;
    }

    /// Whether the page still has to scroll to the current match.
    pub fn scroll_waits(&self) -> bool {
        self.scroll
    }

    /// Matches on the page drawn last.
    pub fn matches(&self) -> usize {
        self.count
    }

    /// There is a text and the page drawn for it held no match.
    pub fn no_match(&self) -> bool {
        !self.needle.is_empty() && self.drawn && self.count == 0
    }

    /// Whether the page scrolls to the current match now; asked once per
    /// current match drawn.
    pub fn take_scroll(&mut self) -> bool {
        std::mem::take(&mut self.scroll)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Draws a page of (segment, label) options and returns their marks.
    fn page(f: &mut Finder, options: &[(&str, &str)]) -> Vec<Mark> {
        f.begin_page();
        let marks = options.iter().map(|(s, l)| f.option(s, l)).collect();
        f.end_page();
        marks
    }

    const PAGE: &[(&str, &str)] = &[
        ("Search", "Show files on disconnected drives"),
        ("Indexing", "Index all hard drives and SSDs"),
        (
            "Indexing",
            "Also index hard drives and SSDs I connect later",
        ),
        ("Appearance", "Accent color"),
    ];

    fn matched(marks: &[Mark]) -> Vec<bool> {
        marks.iter().map(|m| m.matched).collect()
    }

    fn current(marks: &[Mark]) -> Vec<bool> {
        marks.iter().map(|m| m.current).collect()
    }

    #[test]
    fn a_label_that_holds_the_text_matches() {
        let mut f = Finder::default();
        f.set_text("disconnected");
        let marks = page(&mut f, PAGE);
        assert_eq!(matched(&marks), [true, false, false, false]);
        assert_eq!(f.matches(), 1);
    }

    #[test]
    fn letter_case_does_not_matter() {
        let mut f = Finder::default();
        f.set_text("ACCENT");
        assert_eq!(matched(&page(&mut f, PAGE)), [false, false, false, true]);
    }

    #[test]
    fn a_segment_title_match_marks_every_option_of_the_segment() {
        let mut f = Finder::default();
        f.set_text("indexing");
        assert!(f.segment("Indexing"));
        assert!(!f.segment("Search"));
        assert_eq!(matched(&page(&mut f, PAGE)), [false, true, true, false]);
    }

    #[test]
    fn a_segment_found_by_its_title_is_a_match_without_options() {
        let mut f = Finder::default();
        f.set_text("plug");
        // The page names each segment's title as its first option.
        let marks = page(&mut f, &[("Search", "Search"), ("Plugins", "Plugins")]);
        assert_eq!(matched(&marks), [false, true]);
        assert_eq!(current(&marks), [false, true]);
        assert!(!f.no_match());
    }

    #[test]
    fn the_first_match_in_page_order_is_the_current_one() {
        let mut f = Finder::default();
        f.set_text("hard");
        assert_eq!(current(&page(&mut f, PAGE)), [false, true, false, false]);
    }

    #[test]
    fn next_goes_on_and_wraps_to_the_first() {
        let mut f = Finder::default();
        f.set_text("hard");
        page(&mut f, PAGE);
        f.next();
        assert_eq!(current(&page(&mut f, PAGE)), [false, false, true, false]);
        f.next();
        assert_eq!(current(&page(&mut f, PAGE)), [false, true, false, false]);
    }

    #[test]
    fn a_text_nothing_holds_is_no_match() {
        let mut f = Finder::default();
        f.set_text("zzz");
        assert!(!f.no_match(), "not before a page was drawn for it");
        let marks = page(&mut f, PAGE);
        assert_eq!(matched(&marks), [false; 4]);
        assert!(f.no_match());
        f.next();
        assert_eq!(current(&page(&mut f, PAGE)), [false; 4]);
    }

    #[test]
    fn an_empty_text_clears_the_marks() {
        let mut f = Finder::default();
        f.set_text("hard");
        page(&mut f, PAGE);
        f.set_text("");
        assert_eq!(page(&mut f, PAGE), [Mark::default(); 4]);
        assert!(!f.no_match());
        assert!(!f.segment("Indexing"));
        f.set_text("   ");
        assert_eq!(matched(&page(&mut f, PAGE)), [false; 4]);
    }

    #[test]
    fn a_new_text_starts_at_its_first_match() {
        let mut f = Finder::default();
        f.set_text("hard");
        page(&mut f, PAGE);
        f.next();
        f.set_text("hard drives");
        assert_eq!(current(&page(&mut f, PAGE)), [false, true, false, false]);
    }

    #[test]
    fn the_page_scrolls_once_per_text_and_once_per_next() {
        let mut f = Finder::default();
        assert!(!f.take_scroll());
        f.set_text("hard");
        assert!(f.take_scroll());
        assert!(!f.take_scroll());
        f.next();
        assert!(!f.take_scroll(), "no page drawn yet: nothing to go on to");
        page(&mut f, PAGE);
        f.next();
        assert!(f.take_scroll());
        f.set_text("");
        assert!(!f.take_scroll());
    }

    #[test]
    fn a_match_that_shows_up_later_does_not_scroll() {
        let mut f = Finder::default();
        f.set_text("accent");
        page(&mut f, &PAGE[..2]);
        assert!(f.no_match());
        page(&mut f, PAGE);
        assert!(!f.take_scroll());
    }

    #[test]
    fn spaces_around_the_text_do_not_count() {
        let mut f = Finder::default();
        f.set_text(" hard ");
        assert_eq!(matched(&page(&mut f, PAGE)), [false, true, true, false]);
    }

    #[test]
    fn letters_beyond_ascii_match_in_any_case() {
        let mut f = Finder::default();
        f.set_text("ÉTÉ");
        assert_eq!(matched(&page(&mut f, &[("Plugins", "Bel été")])), [true]);
    }

    #[test]
    fn the_same_text_again_keeps_the_place() {
        let mut f = Finder::default();
        f.set_text("hard");
        page(&mut f, PAGE);
        f.next();
        f.take_scroll();
        f.set_text("hard");
        assert!(!f.take_scroll());
        assert_eq!(current(&page(&mut f, PAGE)), [false, false, true, false]);
    }

    #[test]
    fn fewer_matches_than_before_put_the_current_one_back_inside() {
        let mut f = Finder::default();
        f.set_text("hard");
        page(&mut f, PAGE);
        f.next();
        let fewer = &PAGE[..2];
        page(&mut f, fewer);
        assert_eq!(current(&page(&mut f, fewer)), [false, true]);
    }
}
