//! The work waiting for each image, and the counts.

use core_protocol::message::{ImageId, MAX_MESSAGE};

use crate::blocks::Blocks;
use crate::records::{Task, Work, WorkState};
use crate::store::{Got, MediaDb};
use crate::{Error, Result};

/// The numbers of the settings page.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub images: u64,
    /// For OCR, categories, faces and documents, in `WorkState::ALL`'s
    /// order: waiting, done, failed, skipped, no access, online only.
    pub work: [[u64; WorkState::ALL.len()]; 4],
    /// For each of them, files whose text is stored in part.
    pub cut: [u64; 4],
}

/// A reason, cut to what a message may hold.
fn cut(reason: &str) -> &str {
    let mut end = reason.len().min(MAX_MESSAGE);
    while !reason.is_char_boundary(end) {
        end -= 1;
    }
    &reason[..end]
}

/// Waiting from nothing: no tries, no reason. The model stays, so a kept
/// result still says what made it.
pub(crate) fn anew(work: &mut Work) {
    work.state = WorkState::Waiting;
    work.tries = 0;
    work.reason.clear();
}

impl MediaDb {
    fn change(&self, id: ImageId, task: Task, change: impl FnOnce(&mut Work)) -> Result<Work> {
        let (_writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let mut w = self.begin(un)?;
        if !w.known(id)? {
            // Its block may just have been refused and removed.
            w.commit()?;
            return Err(Error::NoImage);
        }
        let work = w.mark(id, task, change)?;
        w.commit()?;
        Ok(work)
    }

    /// Where a kind of work stands for an image.
    pub fn work(&self, id: ImageId, task: Task) -> Result<Option<Work>> {
        let keys = self.keys()?;
        match Blocks::new(self.reader()?, keys).file(id)? {
            Got::Some(file) => Ok(Some(file.work(task))),
            Got::None => Ok(None),
            // Its block is removed; the file is new at the next look.
            Got::Bad => match self.change(id, task, |_| {}) {
                Ok(work) => Ok(Some(work)),
                Err(Error::NoImage) => Ok(None),
                Err(e) => Err(e),
            },
        }
    }

    /// The first image waiting for a kind of work, after the given one.
    pub fn next(&self, task: Task, after: Option<ImageId>) -> Result<Option<ImageId>> {
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        let from = match after {
            None => 0,
            Some(u64::MAX) => return Ok(None),
            Some(id) => id + 1,
        };
        let (task, waiting) = (task.number(), WorkState::Waiting.number());
        let mut range = un
            .queue
            .range((task, waiting, from)..=(task, waiting, u64::MAX));
        Ok(range.next().map(|&(_, _, id)| id))
    }

    /// The work failed; gives the number of tries so far.
    pub fn failed(&self, id: ImageId, task: Task, reason: &str) -> Result<u32> {
        let work = self.change(id, task, |work| {
            work.state = WorkState::Failed;
            work.tries = work.tries.saturating_add(1);
            work.reason = cut(reason).to_string();
        })?;
        Ok(work.tries)
    }

    /// The work waits again; its tries stay.
    pub fn waiting(&self, id: ImageId, task: Task) -> Result<()> {
        self.change(id, task, |work| work.state = WorkState::Waiting)?;
        Ok(())
    }

    /// The work is left, for the reason `state` says; no try is counted,
    /// and what was read earlier stays.
    pub fn set_aside(&self, id: ImageId, task: Task, state: WorkState) -> Result<()> {
        self.change(id, task, |work| work.state = state)?;
        Ok(())
    }

    /// The images whose work of a kind stands so.
    pub fn in_state(&self, task: Task, state: WorkState) -> Result<Vec<ImageId>> {
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        let (task, state) = (task.number(), state.number());
        let range = un.queue.range((task, state, 0)..=(task, state, u64::MAX));
        Ok(range.map(|&(_, _, id)| id).collect())
    }

    fn requeue(&self, task: Task, from: &[WorkState], other_than: Option<&str>) -> Result<u64> {
        let (_writing, mut guard) = self.writer()?;
        let un = guard.as_mut().ok_or(Error::Locked)?;
        let ids: Vec<u64> = un
            .queue
            .iter()
            .filter(|(t, state, _)| {
                *t == task.number() && from.iter().any(|s| s.number() == *state)
            })
            .map(|&(_, _, id)| id)
            .collect();
        let mut w = self.begin(un)?;
        let mut count = 0;
        for id in ids {
            let file = w.file(id)?;
            let same = |m| file.as_ref().is_some_and(|f| f.work(task).model == m);
            if other_than.is_some_and(same) {
                continue;
            }
            w.mark(id, task, anew)?;
            count += 1;
        }
        w.commit()?;
        Ok(count)
    }

    /// Work of a kind that failed, was skipped or had no access to the file
    /// waits again, from nothing.
    pub fn retry(&self, task: Task) -> Result<u64> {
        let from = [WorkState::Failed, WorkState::Skipped, WorkState::NoAccess];
        self.requeue(task, &from, None)
    }

    /// Work done by another model than this one waits again. Its result
    /// stays until the new one replaces it.
    pub fn requeue_other(&self, task: Task, model: &str) -> Result<u64> {
        self.requeue(task, &[WorkState::Done], Some(model))
    }

    pub fn counts(&self) -> Result<Counts> {
        let guard = self.guard();
        let un = guard.as_ref().ok_or(Error::Locked)?;
        let mut counts = Counts::default();
        for &(task, state, _) in &un.queue {
            if let Some(n) = counts
                .work
                .get_mut(task as usize)
                .and_then(|row| row.get_mut(state as usize))
            {
                *n += 1;
            }
        }
        for &task in un.cut.values() {
            if let Some(n) = counts.cut.get_mut(usize::from(task)) {
                *n += 1;
            }
        }
        // Every file is read as a document or by OCR, wherever that stands.
        let read = [Task::Ocr, Task::Text].map(|task| counts.work[usize::from(task.number())]);
        counts.images = read.iter().flatten().sum();
        Ok(counts)
    }
}

#[cfg(test)]
#[path = "work_tests.rs"]
mod tests;
