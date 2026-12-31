//! The paired machines, kept in `peers.toml` in the service's data folder.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::identity::{Key, from_hex, to_hex};
use crate::node::plain_name;

const FILE: &str = "peers.toml";

/// A paired machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Peer {
    pub name: String,
    pub key: Key,
    /// "Include in search".
    pub on: bool,
    /// "Allow opening and copying files": it may read files of this machine's index.
    pub files: bool,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Text {
    peers: Vec<TextPeer>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TextPeer {
    name: String,
    key: String,
    on: bool,
    #[serde(default)]
    files: bool,
}

pub(crate) struct Store {
    path: PathBuf,
    peers: Vec<Peer>,
}

fn invalid(what: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.into())
}

/// The file's text as paired machines. A key that is not 64 hex digits, a
/// name that may not be shown or a name twice is an error. The errors say
/// nothing of the file's text: they reach the log.
fn read(text: &str) -> io::Result<Vec<Peer>> {
    let t: Text = toml::from_str(text)
        .map_err(|_| invalid("peers.toml cannot be read as a list of machines"))?;
    let mut peers: Vec<Peer> = Vec::new();
    for p in t.peers {
        let key = from_hex(&p.key).ok_or_else(|| invalid("peers.toml: a machine's key"))?;
        if !plain_name(&p.name) || peers.iter().any(|q| q.name == p.name) {
            return Err(invalid("peers.toml: a machine's name"));
        }
        peers.push(Peer {
            name: p.name,
            key,
            on: p.on,
            files: p.files,
        });
    }
    Ok(peers)
}

fn write(peers: &[Peer]) -> io::Result<String> {
    let t = Text {
        peers: peers
            .iter()
            .map(|p| TextPeer {
                name: p.name.clone(),
                key: to_hex(&p.key),
                on: p.on,
                files: p.files,
            })
            .collect(),
    };
    toml::to_string(&t).map_err(|e| invalid(e.to_string()))
}

impl Store {
    /// The paired machines in `folder`; none when the file is not there.
    /// A file that cannot be read as one is an error and is left as it is.
    pub fn load(folder: &Path) -> io::Result<Self> {
        let path = folder.join(FILE);
        let peers = match fs::read_to_string(&path) {
            Ok(text) => read(&text)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        Ok(Self { path, peers })
    }

    pub fn peers(&self) -> &[Peer] {
        &self.peers
    }

    pub fn by_key(&self, key: &Key) -> Option<&Peer> {
        self.peers.iter().find(|p| &p.key == key)
    }

    pub fn by_name(&self, name: &str) -> Option<&Peer> {
        self.peers.iter().find(|p| p.name == name)
    }

    /// Pairs a machine, on and without files. One of the same name or key is replaced.
    pub fn add(&mut self, name: &str, key: &Key) -> io::Result<()> {
        if !plain_name(name) {
            return Err(invalid("a machine's name"));
        }
        let mut next = self.peers.clone();
        next.retain(|p| p.name != name && &p.key != key);
        next.push(Peer {
            name: name.to_owned(),
            key: *key,
            on: true,
            files: false,
        });
        self.replace(next)
    }

    /// Whether the machine was paired.
    pub fn remove(&mut self, name: &str) -> io::Result<bool> {
        let mut next = self.peers.clone();
        next.retain(|p| p.name != name);
        let was = next.len() != self.peers.len();
        if was {
            self.replace(next)?;
        }
        Ok(was)
    }

    /// Changes what is kept of a machine. Whether it is paired.
    pub fn change(&mut self, name: &str, change: impl FnOnce(&mut Peer)) -> io::Result<bool> {
        let mut next = self.peers.clone();
        let Some(p) = next.iter_mut().find(|p| p.name == name) else {
            return Ok(false);
        };
        change(p);
        self.replace(next)?;
        Ok(true)
    }

    /// Writes the list, then holds it: what is held is what is on disk.
    fn replace(&mut self, next: Vec<Peer>) -> io::Result<()> {
        let text = write(&next)?;
        let part = self.path.with_extension("toml.part");
        let mut file = fs::File::create(&part)?;
        file.write_all(text.as_bytes())?;
        // On the disk before it takes the old list's place.
        file.sync_all()?;
        drop(file);
        fs::rename(&part, &self.path)?;
        self.peers = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(name: &str, byte: u8, on: bool) -> Peer {
        Peer {
            name: name.into(),
            key: [byte; 32],
            on,
            files: false,
        }
    }

    #[test]
    fn the_written_text_reads_back_the_same() {
        let mut peers = vec![peer("desk", 1, true), peer("laptop", 2, false)];
        peers[1].files = true;
        assert_eq!(read(&write(&peers).unwrap()).unwrap(), peers);
        assert!(read("").unwrap().is_empty());
    }

    #[test]
    fn copying_is_off_unless_the_list_says_on() {
        let key = "ab".repeat(32);
        let text = format!("[[peers]]\nname = \"desk\"\nkey = \"{key}\"\non = true\n");
        assert!(!read(&text).unwrap()[0].files);
    }

    #[test]
    fn an_error_holds_nothing_of_the_files_text() {
        let e = read("[[peers]]\nname = \"desk-of-zoe\nkey = 1\n").unwrap_err();
        assert!(!e.to_string().contains("zoe"), "{e}");
    }

    #[test]
    fn a_name_that_may_not_be_shown_is_refused() {
        let key = "ab".repeat(32);
        let long = "x".repeat(300);
        for name in ["line\\nbreak", long.as_str()] {
            let text = format!("[[peers]]\nname = \"{name}\"\nkey = \"{key}\"\non = true\n");
            assert!(read(&text).is_err(), "{name}");
        }
    }

    #[test]
    fn a_damaged_list_is_an_error() {
        let key = "ab".repeat(32);
        for text in [
            "peers = 3".to_owned(),
            "[[peers]]\nname = \"desk\"\nkey = \"abc\"\non = true\n".to_owned(),
            format!("[[peers]]\nname = \"\"\nkey = \"{key}\"\non = true\n"),
            format!("[[peers]]\nname = \"desk\"\nkey = \"{key}\"\non = true\nmore = 1\n"),
            format!(
                "[[peers]]\nname = \"desk\"\nkey = \"{key}\"\non = true\n\
                 [[peers]]\nname = \"desk\"\nkey = \"{key}\"\non = true\n"
            ),
        ] {
            assert!(read(&text).is_err(), "{text}");
        }
    }
}
