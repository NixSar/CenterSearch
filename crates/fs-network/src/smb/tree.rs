//! The connected shares as one folder: `server/share` and what is on it.
//! A thread reads the kernel's questions and passes each to the share it is
//! about.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Read, Write};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::change::Space;
use super::fuse::{self, Ask, Owner, Question};
use super::nodes::{Nodes, inside, is_in};
use super::share::{FOLDER, Found, Share};
use super::worker::{Connect, Job, Worker};

pub struct Shared {
    device: File,
    pub owner: Owner,
    nodes: Mutex<Nodes>,
    /// The shares, by `server/share/folder`.
    places: Mutex<BTreeMap<String, Sender<Job>>>,
}

/// The folder the shares are in, at the open `/dev/fuse` given.
pub struct Tree(Arc<Shared>);

impl Tree {
    pub fn start(device: File, owner: Owner) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            device,
            owner,
            nodes: Mutex::default(),
            places: Mutex::default(),
        });
        let own = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("network folders".into())
            .spawn(move || own.answer_all())?;
        Ok(Self(shared))
    }

    /// Shows `share` at `place`, in the stead of one there before.
    pub fn add(&self, place: &str, share: Share, connect: Connect) -> std::io::Result<()> {
        let worker = Worker::new(Arc::clone(&self.0), connect, share);
        let (jobs, asked) = channel();
        std::thread::Builder::new()
            .name(format!("network folder {place}"))
            .spawn(move || worker.run(&asked))?;
        self.0.places().insert(place.to_owned(), jobs);
        Ok(())
    }

    /// The place of the share that shows `path`.
    pub fn place_of(&self, path: &str) -> Option<String> {
        let places = self.0.places();
        place_of(&places, path).map(|(place, _)| place.clone())
    }

    /// Disconnects the shares `keep` does not name; whether any is left.
    pub fn close_others(&self, keep: impl Fn(&str) -> bool) -> bool {
        let mut places = self.0.places();
        places.retain(|place, _| keep(place));
        !places.is_empty()
    }
}

/// The share with the longest place at or above `path`.
fn place_of<'a, T>(places: &'a BTreeMap<String, T>, path: &str) -> Option<(&'a String, &'a T)> {
    let over = places.iter().filter(|(place, _)| is_in(path, place));
    over.max_by_key(|(place, _)| place.len())
}

/// The names in the folder `path`, which is above some shares and on none;
/// `None` when it is above none.
fn above<T>(places: &BTreeMap<String, T>, path: &str) -> Option<Vec<Found>> {
    let mut names: Vec<&str> = places
        .keys()
        .filter(|place| is_in(place, path) && *place != path)
        .filter_map(|place| {
            place[path.len()..]
                .trim_start_matches('/')
                .split('/')
                .next()
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    let folder = |name: &str| Found {
        name: name.to_owned(),
        attributes: FOLDER,
        ..Found::default()
    };
    (path.is_empty() || !names.is_empty()).then(|| names.into_iter().map(folder).collect())
}

impl Shared {
    pub fn nodes(&self) -> MutexGuard<'_, Nodes> {
        self.nodes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn places(&self) -> MutexGuard<'_, BTreeMap<String, Sender<Job>>> {
        self.places.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn answer(&self, unique: u64, done: Result<&[u8], i32>) {
        // It fails when nobody waits for the answer any more.
        let _ = (&self.device).write(&fuse::answer(unique, done));
    }

    /// Lines `from` on of the listing of the folder at `path`, as many as
    /// `room` holds. `full`: with everything about each file, which then has
    /// its number given out.
    pub fn lines(&self, path: &str, all: &[Found], from: u64, room: u32, full: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let mut nodes = self.nodes();
        for (n, found) in all.iter().enumerate().skip(from as usize) {
            let line = fuse::line(found, n as u64 + 1);
            let head = if full { fuse::ENTRY } else { 0 };
            if out.len() + head + line.len() > room as usize {
                break;
            }
            if full {
                let folder = found.attributes & FOLDER != 0 && !found.link;
                let node = nodes.give(&inside(path, &found.name), folder);
                out.extend(fuse::entry(node, found, self.owner));
            }
            out.extend(line);
        }
        out
    }

    /// Answers a question, or has the share it is about do so.
    fn pass(&self, q: Question) {
        let Question { unique, node, ask } = q;
        match &ask {
            Ask::Forget(given) => {
                let mut nodes = self.nodes();
                given
                    .iter()
                    .for_each(|(node, times)| nodes.forget(*node, *times));
                return;
            }
            Ask::Ignored => return,
            Ask::Begin {
                major,
                minor,
                ahead,
                flags,
            } => {
                let told = fuse::begin(*major, *minor, *ahead, *flags);
                return self.answer(unique, told.as_deref().ok_or(libc::EPROTO));
            }
            Ask::Unknown => return self.answer(unique, Err(libc::ENOSYS)),
            Ask::OddName => return self.answer(unique, Err(libc::ENOENT)),
            _ => {}
        }
        let nodes = self.nodes();
        let Some(folder) = nodes.path(node) else {
            drop(nodes);
            return self.answer(unique, Err(libc::ESTALE));
        };
        let (path, to) = match &ask {
            Ask::Look(name)
            | Ask::MakeFolder(name)
            | Ask::Delete { name, .. }
            | Ask::Create { name, .. } => (inside(folder, name), String::new()),
            Ask::Rename { name, to, new, .. } => {
                let to = nodes.path(*to).map(|to| inside(to, new));
                (inside(folder, name), to.unwrap_or_default())
            }
            _ => (folder.to_owned(), String::new()),
        };
        drop(nodes);
        let places = self.places();
        let Some((place, jobs)) = place_of(&places, &path) else {
            let names = above(&places, &path);
            drop(places);
            return self.own(unique, node, &path, &ask, names);
        };
        // The folder a share is shown at is not the share's to change.
        let own = |path: &str| path == place;
        let done = match &ask {
            Ask::Rename { .. } if place_of(&places, &to).map(|(p, _)| p) != Some(place) => {
                Err(libc::EXDEV)
            }
            Ask::Rename { .. } | Ask::Delete { .. } if own(&path) || own(&to) => Err(libc::EBUSY),
            _ => {
                let job = Job {
                    unique,
                    node,
                    path,
                    to,
                    ask,
                };
                jobs.send(job).map_err(|_| libc::ENOTCONN)
            }
        };
        drop(places);
        if let Err(code) = done {
            self.answer(unique, Err(code));
        }
    }

    /// Answers for a folder above the shares, which holds `names`.
    fn own(&self, unique: u64, node: u64, path: &str, ask: &Ask, names: Option<Vec<Found>>) {
        let folder = Found {
            attributes: FOLDER,
            ..Found::default()
        };
        let done = match (names, ask) {
            (None, _) => Err(libc::ENOENT),
            (_, Ask::Look(_)) => {
                let node = self.nodes().give(path, true);
                Ok(fuse::entry(node, &folder, self.owner))
            }
            (_, Ask::Details) => Ok(fuse::details(node, &folder, self.owner)),
            (_, Ask::OpenFolder) => Ok(fuse::opened(0)),
            (
                Some(names),
                Ask::List {
                    from, room, full, ..
                },
            ) => Ok(self.lines(path, &names, *from, *room, *full)),
            (_, Ask::CloseFolder(_)) => Ok(Vec::new()),
            (_, Ask::Space) => Ok(fuse::space(Space::default())),
            _ => Err(libc::EROFS),
        };
        self.answer(unique, done.as_deref().map_err(|code| *code));
    }

    /// Passes on every question until the folder is unmounted.
    fn answer_all(&self) {
        let mut room = vec![0; fuse::ROOM];
        loop {
            match (&self.device).read(&mut room) {
                Ok(0) => break,
                Ok(len) => {
                    if let Some(q) = fuse::question(&room[..len]) {
                        self.pass(q);
                    }
                }
                Err(e) => match e.raw_os_error() {
                    // Taken back before it was read.
                    Some(libc::EINTR | libc::EAGAIN | libc::ENOENT) => {}
                    _ => break,
                },
            }
        }
        // Their threads end with the last of them gone.
        self.places().clear();
    }
}
