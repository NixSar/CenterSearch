//! Text as it grows, up to a limit.

#[derive(Debug)]
pub struct Text {
    pub text: String,
    /// There is more than was taken.
    pub cut: bool,
    limit: usize,
}

impl Text {
    pub fn new(limit: usize) -> Self {
        Self {
            text: String::new(),
            cut: false,
            limit,
        }
    }

    /// Adds text as it is. Nothing is added after the limit was met.
    pub fn add(&mut self, more: &str) {
        if self.cut {
            return;
        }
        let mut end = more.len().min(self.limit - self.text.len());
        while !more.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&more[..end]);
        self.cut = end < more.len();
    }

    /// Adds text without control characters, every line end as one.
    pub fn lines(&mut self, more: &str) {
        let odd = |c: char| c.is_control() && c != '\n' && c != '\t';
        let mut rest = more;
        while let Some(at) = rest.find(odd) {
            self.add(&rest[..at]);
            let c = rest[at..].chars().next().unwrap_or_default();
            rest = &rest[at + c.len_utf8()..];
            match c {
                '\r' if !rest.starts_with('\n') => self.add("\n"),
                '\x0b' | '\x0c' => self.add("\n"),
                _ => {}
            }
        }
        self.add(rest);
    }

    /// Ends the line, unless nothing is on it.
    pub fn end_line(&mut self) {
        while self.text.ends_with([' ', '\t']) {
            self.text.pop();
        }
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.add("\n");
        }
    }

    /// The text without what is empty at its end.
    pub fn done(mut self) -> (String, bool) {
        self.text.truncate(self.text.trim_end().len());
        (self.text, self.cut)
    }
}
