//! `*` and `?` matching over a whole text.

/// Whether `text` matches `pattern` as a whole: `*` any run of characters
/// (none included), `?` exactly one character. Works on characters, not
/// bytes; runs in time proportional to text times pattern at worst.
pub(crate) fn matches(pattern: &[char], text: &str) -> bool {
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0usize, 0usize);
    // Where the last `*` was, and the text position it is tried from.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            // Let the last `*` take one more character.
            p = sp + 1;
            t = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::matches;

    fn m(p: &str, t: &str) -> bool {
        matches(&p.chars().collect::<Vec<_>>(), t)
    }

    #[test]
    fn stars_and_questions() {
        assert!(m("*.jpg", "beach.jpg"));
        assert!(!m("*.jpg", "beach.jpg.txt"));
        assert!(m("img_??.png", "img_01.png"));
        assert!(!m("img_??.png", "img_1.png"));
        assert!(m("*", ""));
        assert!(m("a*b*c", "aXXbYYc"));
        assert!(!m("a*b*c", "aXXbYY"));
        assert!(m("\u{E9}?i", "\u{E9}pi"));
        assert!(m("?", "\u{10D}"));
        assert!(m("**x", "x"));
        // A `*` in the text, as Linux names may hold.
        assert!(m("*b", "*ab"));
        assert!(m("a*c", "a*bc"));
        assert!(!m("", "x"));
        assert!(m("", ""));
    }
}
