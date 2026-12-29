//! Puts a full read of an NTFS drive into the index.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use index_store::ignore::Ignored;
use index_store::{Index, NewEntry, VolumeId, VolumeState};

use crate::device;
use crate::read::{LeftOut, full_read};
use crate::record::ROOT;
use crate::source::{self, Opener};

/// What a full read put into the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub entries: usize,
    /// File records that could not be read.
    pub damaged: u64,
    /// Names the index cannot hold.
    pub unnamed: u64,
    pub took: Duration,
}

/// Reads the whole file table of the drive whose top folder is `root` and
/// switches the result in at once; searches use the old entries until
/// then. The volume's top folder key is [`crate::record::ROOT`]. A volume
/// marked offline is not read. On failure the volume keeps its entries
/// and its state from before.
pub fn read_into(
    index: &Index,
    volume: VolumeId,
    root: &Path,
    excluded: &[PathBuf],
) -> io::Result<Report> {
    let start = Instant::now();
    let before = begin(index, volume)?;
    let parts: Vec<Vec<String>> = excluded.iter().filter_map(|p| below(root, p)).collect();
    let read = device::open(root).and_then(|v| full_read(&v, &parts));
    let states = (VolumeState::Updating, before);
    switch_in(index, volume, states, read, start, &|| true)
}

/// Whether the drive whose top folder is `root` can be read as NTFS: its
/// device opens, its boot sector is NTFS's and the file table's own record
/// reads. Nothing is changed. The answer is the number of file records in
/// the table, about the number of files and folders on the drive. The drive
/// is opened with `opener`, or by this program itself.
pub fn usable(opener: Option<&Arc<dyn Opener>>, root: &Path) -> io::Result<u64> {
    source::open(opener, root)?.files()
}

/// A full read of the drive whose top folder is `root`, for a caller that
/// puts the entries into the index itself (fs-generic on Linux). The top
/// folder's key is [`crate::record::ROOT`]. The `excluded` folders and what
/// is `ignored` are left out. The drive is opened with `opener`, or by this
/// program itself.
pub fn full_read_of(
    opener: Option<&Arc<dyn Opener>>,
    root: &Path,
    excluded: &[PathBuf],
    ignored: &Ignored,
) -> io::Result<Vec<NewEntry>> {
    let left_out = LeftOut {
        folders: excluded.iter().filter_map(|p| below(root, p)).collect(),
        ignored: ignored.clone(),
    };
    let table = source::open(opener, root)?.table(&|| false)?;
    Ok(table.below(ROOT, &left_out).entries)
}

/// Puts a full read's result into the index of a volume that is still in
/// the state `while_in`, or gives the volume back its state from before
/// `before` when the read failed. Nothing is changed once `wanted` says no.
pub(crate) fn switch_in(
    index: &Index,
    volume: VolumeId,
    (while_in, before): (VolumeState, Option<VolumeState>),
    read: io::Result<crate::read::FullRead>,
    start: Instant,
    wanted: &dyn Fn() -> bool,
) -> io::Result<Report> {
    let read = match read {
        Ok(read) => read,
        Err(e) => {
            if let Some(state) = before {
                index.update_state(volume, |s| (s == VolumeState::Updating).then_some(state));
            }
            return Err(e);
        }
    };
    let entries = read.entries.len();
    // Only if nobody (the service marking the drive offline) changed the
    // state meanwhile.
    if index.state(volume) == Some(while_in)
        && index.replace_if(volume, read.entries, wanted).is_some()
    {
        index.update_state(volume, |s| {
            (s == VolumeState::Updating).then_some(VolumeState::Online)
        });
    }
    Ok(Report {
        entries,
        damaged: read.damaged,
        unnamed: read.unnamed,
        took: start.elapsed(),
    })
}

/// Marks the volume updating unless it is offline; its state from before.
pub(crate) fn begin(index: &Index, volume: VolumeId) -> io::Result<Option<VolumeState>> {
    let mut before = None;
    let allowed = index.update_state(volume, |s| {
        before = Some(s);
        (!matches!(s, VolumeState::Offline { .. })).then_some(VolumeState::Updating)
    });
    if allowed {
        Ok(before)
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotFound,
            "no such volume, or it is offline",
        ))
    }
}

/// `path`'s names below `root`; `None` when it is not below it.
pub(crate) fn below(root: &Path, path: &Path) -> Option<Vec<String>> {
    let rest = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    (!parts.is_empty()).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excluded_paths_become_names_below_the_top() {
        let root = Path::new(if cfg!(windows) { r"G:\" } else { "/mnt/d" });
        let inside = root.join("a").join("b c");
        assert_eq!(below(root, &inside), Some(vec!["a".into(), "b c".into()]));
        assert_eq!(below(root, root), None);
        assert_eq!(below(root, Path::new("/elsewhere/a")), None);
    }
}
