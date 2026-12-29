//! The room on the drive that holds the index and the text plugins read.

use core_protocol::images::ImagesStatus;
use core_protocol::message::Space;

use crate::Folders;

/// Taken for the text of a file until some files are read.
const TEXT_OF_A_FILE: u64 = 4096;

/// `None` when the system does not say how much is free.
pub(crate) fn of(folders: &Folders, index_bytes: u64, images: &ImagesStatus) -> Option<Space> {
    Some(Space {
        free: crate::sys::free_bytes(&folders.data).ok()?,
        needed: needed(index_bytes, images),
    })
}

/// The index is saved as a new file before the old one goes. The text of
/// the files that wait is taken to be as long as that of those read.
fn needed(index_bytes: u64, images: &ImagesStatus) -> u64 {
    let (mut waiting, mut done) = (0, 0);
    for work in &images.work {
        waiting += work.waiting;
        done += work.done;
    }
    // The file has a size of its own, which few files say nothing about.
    let each = if done < 1000 {
        TEXT_OF_A_FILE
    } else {
        images.stored_bytes / done
    };
    index_bytes.saturating_add(waiting.saturating_mul(each))
}

#[cfg(test)]
mod tests {
    use core_protocol::images::{WorkKind, WorkStatus};

    use super::*;

    #[test]
    fn the_next_save_and_the_text_still_to_be_read_need_room() {
        let mut images = ImagesStatus {
            stored_bytes: 20_000_000,
            ..ImagesStatus::default()
        };
        assert_eq!(needed(500, &images), 500);
        images.work.push(WorkStatus {
            task: WorkKind::Ocr,
            waiting: 100,
            done: 10,
            failed: 0,
            cut: 0,
            skipped: 0,
            no_access: 0,
            online_only: 0,
            per_minute: 0.0,
            worker: String::new(),
        });
        assert_eq!(needed(500, &images), 500 + 100 * TEXT_OF_A_FILE);
        images.work[0].done = 2000;
        assert_eq!(needed(500, &images), 500 + 100 * 10_000);
    }

    #[test]
    fn the_system_says_how_much_is_free() {
        let here = std::env::current_dir().unwrap();
        assert!(crate::sys::free_bytes(&here).unwrap() > 0);
        assert!(crate::sys::free_bytes(&here.join("not there")).is_err());
    }
}
