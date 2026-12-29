//! The numbers files are known to the kernel by. A path is
//! `server/share/folder/file`; that of the top folder is empty.

use std::collections::HashMap;

use super::fuse::ROOT;

struct Node {
    path: String,
    folder: bool,
    /// How often the number was given out and not given back.
    given: u64,
}

#[derive(Default)]
pub struct Nodes {
    known: HashMap<u64, Node>,
    numbers: HashMap<String, u64>,
    last: u64,
}

/// `name` in the folder at `path`.
pub fn inside(path: &str, name: &str) -> String {
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// Whether `path` is `folder` or below it.
pub fn is_in(path: &str, folder: &str) -> bool {
    folder.is_empty()
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

impl Nodes {
    pub fn path(&self, node: u64) -> Option<&str> {
        if node == ROOT {
            return Some("");
        }
        self.known.get(&node).map(|n| n.path.as_str())
    }

    /// The number of what is at `path`, given out once more. What was a file
    /// and is a folder now, or the other way round, gets a new one.
    pub fn give(&mut self, path: &str, folder: bool) -> u64 {
        if let Some(number) = self.numbers.get(path)
            && let Some(node) = self.known.get_mut(number)
            && node.folder == folder
        {
            node.given += 1;
            return *number;
        }
        self.last = self.last.max(ROOT) + 1;
        self.numbers.insert(path.to_owned(), self.last);
        let node = Node {
            path: path.to_owned(),
            folder,
            given: 1,
        };
        self.known.insert(self.last, node);
        self.last
    }

    /// Gives a number back `times` times.
    pub fn forget(&mut self, node: u64, times: u64) {
        let Some(known) = self.known.get_mut(&node) else {
            return;
        };
        known.given = known.given.saturating_sub(times);
        if known.given == 0
            && let Some(known) = self.known.remove(&node)
            && self.numbers.get(&known.path) == Some(&node)
        {
            self.numbers.remove(&known.path);
        }
    }

    /// What is at `path` was deleted: a new file there is another one.
    pub fn gone(&mut self, path: &str) {
        self.numbers.remove(path);
    }

    pub fn renamed(&mut self, from: &str, to: &str) {
        self.gone(to);
        for (number, node) in &mut self.known {
            if is_in(&node.path, from) {
                let new = format!("{to}{}", &node.path[from.len()..]);
                if self.numbers.get(&node.path) == Some(number) {
                    self.numbers.remove(&node.path);
                    self.numbers.insert(new.clone(), *number);
                }
                node.path = new;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_stays_until_it_is_given_back() {
        let mut n = Nodes::default();
        assert_eq!(n.path(ROOT), Some(""));
        let a = n.give("nas/a", false);
        assert_eq!(n.give("nas/a", false), a);
        n.forget(a, 1);
        assert_eq!(n.path(a), Some("nas/a"));
        n.forget(a, 1);
        assert_eq!(n.path(a), None);
        assert_ne!(n.give("nas/a", false), a);
        assert!(n.known.len() == 1 && n.numbers.len() == 1);
    }

    #[test]
    fn another_file_at_the_same_path_gets_its_own_number() {
        let mut n = Nodes::default();
        let a = n.give("nas/a", false);
        let folder = n.give("nas/a", true);
        assert_ne!(a, folder);
        n.forget(a, 1);
        assert_eq!(n.give("nas/a", true), folder);
        n.gone("nas/a");
        assert_ne!(n.give("nas/a", true), folder);
    }

    #[test]
    fn a_renamed_folder_takes_what_is_in_it_along() {
        let mut n = Nodes::default();
        let (dir, file) = (n.give("nas/s/a", true), n.give("nas/s/a/x", false));
        let beside = n.give("nas/s/ab", false);
        n.renamed("nas/s/a", "nas/s/b");
        assert_eq!(n.path(dir), Some("nas/s/b"));
        assert_eq!(n.path(file), Some("nas/s/b/x"));
        assert_eq!(n.path(beside), Some("nas/s/ab"));
        assert_eq!(n.give("nas/s/b/x", false), file);
        assert_ne!(n.give("nas/s/a/x", false), file);
    }
}
