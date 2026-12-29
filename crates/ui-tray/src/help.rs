//! The help shown in the window: its text is part of the program
//! (`help/help.md`, `help/quick.md`), so it needs no network. Read here;
//! drawn by [`crate::help_view`] and the program's Help page.
//!
//! One line is one thing: `# ` a group of topics, `## ` a topic, `### ` a
//! heading in it, `- ` a point of a list, `> searches :: what they find` an
//! example (several searches have two spaces between them), any other a
//! paragraph. `**bold**` and `` `code` `` inside a line. A line that starts
//! with `[windows] ` or `[linux] ` is for that system only.

use preview::markdown::{Block, Kind, Span};

const HELP: &str = include_str!("../help/help.md");
const QUICK: &str = include_str!("../help/quick.md");

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Text(Block),
    Example {
        /// Each is put in the search box by a click.
        searches: Vec<String>,
        finds: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Topic {
    pub group: String,
    pub title: String,
    pub items: Vec<Item>,
}

/// The shortcuts as they are set, for the text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Keys {
    pub shortcut: Option<String>,
    pub preview: Option<String>,
    pub history: Option<String>,
}

pub fn topics(keys: &Keys) -> Vec<Topic> {
    read(HELP, keys, cfg!(windows))
}

/// The examples of the quick reference.
pub fn quick() -> Vec<Item> {
    let topics = read(QUICK, &Keys::default(), cfg!(windows));
    topics.into_iter().flat_map(|t| t.items).collect()
}

fn read(text: &str, keys: &Keys, windows: bool) -> Vec<Topic> {
    let mut group = String::new();
    let mut topics: Vec<Topic> = Vec::new();
    for line in text.lines() {
        let line = match (
            line.strip_prefix("[windows] "),
            line.strip_prefix("[linux] "),
        ) {
            (Some(rest), _) if windows => rest,
            (_, Some(rest)) if !windows => rest,
            (None, None) => line,
            _ => continue,
        };
        if let Some(name) = line.strip_prefix("# ") {
            name.clone_into(&mut group);
        } else if let Some(title) = line.strip_prefix("## ") {
            topics.push(Topic {
                group: group.clone(),
                title: title.to_owned(),
                items: Vec::new(),
            });
        } else if let Some(topic) = topics.last_mut()
            && !line.trim().is_empty()
        {
            topic.items.push(item(line, keys));
        }
    }
    topics
}

fn item(line: &str, keys: &Keys) -> Item {
    if let Some((searches, finds)) = line
        .strip_prefix("> ")
        .and_then(|example| example.split_once(" :: "))
    {
        return Item::Example {
            searches: searches.split("  ").map(str::to_owned).collect(),
            finds: finds.to_owned(),
        };
    }
    let mut block = Block::default();
    let text = if let Some(heading) = line.strip_prefix("### ") {
        block.kind = Kind::Heading(3);
        heading
    } else if let Some(point) = line.strip_prefix("- ") {
        block.lists = 1;
        block.marker = "•".into();
        point
    } else {
        line
    };
    block.spans = spans(&with_keys(text, keys));
    Item::Text(block)
}

fn with_keys(text: &str, keys: &Keys) -> String {
    let mut text = text.to_owned();
    for (name, set) in [
        ("{shortcut}", &keys.shortcut),
        ("{preview}", &keys.preview),
        ("{history}", &keys.history),
    ] {
        text = text.replace(name, set.as_deref().unwrap_or("no shortcut set"));
    }
    text
}

/// The runs of text in one look.
fn spans(line: &str) -> Vec<Span> {
    let mut spans = Vec::new();
    // Every second piece is between two marks.
    for (n, piece) in line.split('`').enumerate() {
        let code = n % 2 == 1;
        let parts: Vec<&str> = if code {
            vec![piece]
        } else {
            piece.split("**").collect()
        };
        for (n, text) in parts.into_iter().enumerate() {
            if !text.is_empty() {
                spans.push(Span {
                    text: text.to_owned(),
                    bold: n % 2 == 1,
                    code,
                    ..Span::default()
                });
            }
        }
    }
    spans
}

impl Topic {
    /// Whether every word of `text` is in its title or its text; upper and
    /// lower case are the same.
    pub fn holds(&self, text: &str) -> bool {
        let mut all = self.title.to_lowercase();
        for item in &self.items {
            all.push('\n');
            match item {
                Item::Text(block) => block.spans.iter().for_each(|s| all.push_str(&s.text)),
                Item::Example { searches, finds } => {
                    all.push_str(&searches.join(" "));
                    all.push(' ');
                    all.push_str(finds);
                }
            }
        }
        let all = all.to_lowercase();
        text.to_lowercase()
            .split_whitespace()
            .all(|word| all.contains(word))
    }
}

#[cfg(test)]
mod tests {
    use query_engine::{Clock, FILTERS, parse};

    use super::*;

    const CLOCK: Clock = Clock {
        now: 1_798_000_000,
        offset_at: &|_| 3600,
    };

    fn keys() -> Keys {
        Keys {
            shortcut: Some("Ctrl+Alt+S".into()),
            preview: Some("Ctrl+P".into()),
            history: None,
        }
    }

    fn examples(topics: &[Topic]) -> Vec<String> {
        let items = topics.iter().flat_map(|t| &t.items);
        items
            .filter_map(|i| match i {
                Item::Example { searches, .. } => Some(searches.clone()),
                Item::Text(_) => None,
            })
            .flatten()
            .collect()
    }

    fn plain(topics: &[Topic]) -> String {
        let mut all = String::new();
        for item in topics.iter().flat_map(|t| &t.items) {
            if let Item::Text(block) = item {
                block.spans.iter().for_each(|s| all.push_str(&s.text));
                all.push('\n');
            }
        }
        all
    }

    #[test]
    fn every_example_is_a_search_the_parser_reads() {
        // A path of the other system is refused by this one's parser.
        let mine = |t: &str| read(t, &keys(), cfg!(windows));
        let mut all = examples(&mine(HELP));
        all.extend(examples(&mine(QUICK)));
        assert!(all.len() > 70, "{}", all.len());
        for search in all {
            assert_eq!(search, search.trim(), "spaces around it");
            if let Err(e) = parse(&search, &CLOCK) {
                panic!("{search}: {e}");
            }
        }
    }

    #[test]
    fn every_filter_is_explained_by_an_example() {
        for windows in [true, false] {
            let all = examples(&read(HELP, &keys(), windows)).join(" ");
            for f in FILTERS {
                assert!(all.contains(&format!("{}:", f.keyword)), "{}:", f.keyword);
            }
        }
    }

    #[test]
    fn the_file_types_listed_are_those_of_the_filters() {
        let said = plain(&read(HELP, &keys(), true));
        for f in FILTERS {
            if let Some(list) = f.extensions() {
                let line = format!("{}: is {}.\n", f.keyword, list.join(", "));
                assert!(said.contains(&line), "{line}");
            }
        }
    }

    #[test]
    fn every_line_is_read_and_no_mark_is_left_in_the_text() {
        for (text, windows) in [(HELP, true), (HELP, false), (QUICK, true), (QUICK, false)] {
            let topics = read(text, &keys(), windows);
            for t in &topics {
                assert!(!t.group.is_empty() && !t.items.is_empty(), "{}", t.title);
            }
            let plain = plain(&topics);
            for mark in [
                "**",
                "`",
                " :: ",
                "[windows]",
                "[linux]",
                "{shortcut}",
                "{preview}",
            ] {
                assert!(!plain.contains(mark), "{mark}");
            }
            for item in topics.iter().flat_map(|t| &t.items) {
                if let Item::Text(block) = item {
                    assert!(block.fits());
                }
            }
        }
    }

    #[test]
    fn a_topic_named_in_the_text_is_there() {
        let topics = read(HELP, &keys(), true);
        let mut named = 0;
        for block in topics.iter().flat_map(|t| &t.items) {
            let Item::Text(block) = block else { continue };
            for pair in block.spans.windows(2) {
                let before = pair[0].text.to_lowercase();
                if before.ends_with("see ") && pair[1].bold {
                    let title = &pair[1].text;
                    assert!(topics.iter().any(|t| &t.title == title), "{title}");
                    named += 1;
                }
            }
        }
        assert!(named >= 5, "{named}");
    }

    #[test]
    fn each_system_has_its_own_paths_and_the_shortcuts_are_those_set() {
        let windows = read(HELP, &keys(), true);
        let linux = read(HELP, &keys(), false);
        assert!(examples(&windows).iter().any(|e| e.contains(r"C:\Photos")));
        assert!(!examples(&linux).iter().any(|e| e.contains(r"C:\")));
        let said = plain(&windows);
        assert!(said.contains("Ctrl+Alt+S: show or hide"));
        assert!(said.contains("no shortcut set: search history"));
    }

    #[test]
    fn a_topic_is_found_by_its_title_text_and_examples() {
        let topics = read(HELP, &keys(), true);
        let found = |text: &str| -> Vec<&str> {
            let held = topics.iter().filter(|t| t.holds(text));
            held.map(|t| t.title.as_str()).collect()
        };
        assert!(found("SIZES").contains(&"Sizes"));
        assert!(found("size:>10mb").contains(&"Sizes"));
        assert!(found("path: partial").is_empty());
        assert!(found("folder's name part").contains(&"Folders"));
        assert_eq!(found("").len(), topics.len());
    }
}
